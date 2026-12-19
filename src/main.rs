//! The Retaskable agent's binary: wires `retaskable_agent`'s pieces together. So far it
//! answers `GET /api/health` on 127.0.0.1 and keeps its outbound link to each cloud.
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use retaskable_agent::env::Env;
use retaskable_agent::program_status::{Linked, Report, StatusWriter};
use retaskable_agent::settings_server::{SettingsServer, StatusSource};
use retaskable_agent::{
    api, backlog, config, connector, hello_settings, link, local_model, network, orchestrator, paths, program_status,
    release, runtime, setup_check, spec_split, store, tags, telemetry, tray,
};

mod agent_view;
mod link_clouds;
mod link_command;
use agent_view::agent_view;
use link_clouds::link_clouds;
use link_command::{auto_link_backlog, link_command};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Below-normal priority first (agent.md section 4: inherited by every session and check this starts, so the computer's
/// own apps stay responsive while tests take every core), before the runtime makes its threads, which inherit it. A
/// release build that fails before its tray is up shows a dialog with the reason (installers/03 section 3.2).
fn main() -> Result<()> {
    if let Err(why) = retaskable_agent::low_priority::lower_self() {
        eprintln!("Couldn't lower the agent's priority: {why}");
    }
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run());
    if let Err(err) = &result {
        retaskable_agent::crash_dialog::on_failure(&format!("{err:#}"));
    }
    result
}

async fn run() -> Result<()> {
    let env = Env::from_process();
    let env = &env;
    // installers/03-the-bundle-agent-bundle.md section 3.7: a release build's own `build.json`,
    // beside the executable, read before anything else so a bad one (section 3.8) stops it here
    // rather than it guessing at its own identity. A checkout has none, and runs as always.
    let exe_path = std::env::current_exe().ok();
    let build = match exe_path.as_deref().map(release::load_build) {
        Some(Err(problem)) => {
            eprintln!("Retaskable couldn't start: {problem}.");
            // Before there is a log folder to name: the dialog says it without "The log is at".
            retaskable_agent::crash_dialog::show_text(
                &retaskable_agent::crash_dialog::crash_text(&problem, None, "Retaskable"),
                "Retaskable",
            );
            std::process::exit(1);
        }
        Some(Ok(build)) => build,
        None => None,
    };
    let version = build
        .as_ref()
        .map(|b| b.version.clone())
        .unwrap_or_else(|| VERSION.to_string());
    // `retaskable --version` (release.ts): a release build's own version, else this crate's.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{version}");
        return Ok(());
    }
    // `retaskable check` (first-run-check.md section 3.1, `npm run check`): print the setup
    // checks and exit without starting the server.
    if std::env::args().nth(1).as_deref() == Some("check") {
        let checks = setup_check::run_setup_checks(env).await;
        println!("{}", setup_check::setup_check_report(&checks));
        std::process::exit(if setup_check::setup_checks_pass(&checks) { 0 } else { 1 });
    }
    // `retaskable map [--json] [--svg <file>] [--repo <dir>]` (docs/specs/app-map.md): the Map's builder by hand.
    if std::env::args().nth(1).as_deref() == Some("map") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(retaskable_agent::map::cli::run(&args));
    }
    // installers/03-the-bundle-agent-bundle.md section 3.3: a release build keeps its files in
    // the OS's own place, not the `.retaskable` a checkout uses, unless `RETASKABLE_DATA_DIR`
    // says otherwise.
    let dir = paths::data_dir(env, build.as_ref());
    // agent-telemetry.md section 5: the three commands for reading the event log and the session
    // transcripts back. Each reads straight from the data dir (a release build's own,
    // section 3.3 of the bundle spec) and exits without starting the server.
    if std::env::args().nth(1).as_deref() == Some("why") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        let Some(item) = telemetry::find_item(&args) else {
            eprintln!("Usage: retaskable why -- <item id> [--since <ISO time | 90m | 6h | 2d>] [--project <id>]");
            std::process::exit(2);
        };
        let since = match telemetry::flag(&args, "since") {
            Some(text) => match telemetry::parse_since(&text, telemetry::now_ms()) {
                Some(ms) => ms,
                None => {
                    eprintln!("--since {text}: give an ISO time or a span such as 90m, 6h or 2d.");
                    std::process::exit(2);
                }
            },
            None => 0,
        };
        let events = telemetry::read_all(&dir, since, i64::MAX, telemetry::flag(&args, "project").as_deref());
        println!("{}", telemetry::why_text(&events, &item));
        std::process::exit(0);
    }
    if std::env::args().nth(1).as_deref() == Some("agent-report") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        let hours = match telemetry::flag(&args, "hours") {
            Some(text) => text.parse::<f64>().ok(),
            None => Some(24.0),
        };
        let Some(hours) = hours.filter(|h| *h > 0.0) else {
            eprintln!("Usage: retaskable agent-report -- [--hours 24] [--project <id>]");
            std::process::exit(2);
        };
        let to = telemetry::now_ms();
        let from = to - (hours * 3_600_000.0) as i64;
        let events = telemetry::read_all(&dir, from, to, telemetry::flag(&args, "project").as_deref());
        println!("{}", telemetry::report_text(&events, from, to));
        std::process::exit(0);
    }
    // docs/specs/agent/06.10-spec-layout.md "Splitting one".
    if std::env::args().nth(1).as_deref() == Some("split-spec") {
        let args: Vec<String> = std::env::args().skip(2).filter(|a| a != "--").collect();
        let max = telemetry::flag(&args, "max");
        let limit = max
            .as_deref()
            .map_or(Some(40_000), |m| m.parse::<usize>().ok().filter(|n| *n > 0));
        let path = args.iter().find(|a| !a.starts_with("--") && Some(*a) != max.as_ref());
        let (Some(path), Some(limit)) = (path, limit) else {
            eprintln!("Usage: retaskable split-spec -- docs/specs/<name>.md [--max 40000]");
            std::process::exit(2);
        };
        match spec_split::split_spec(Path::new("."), Path::new(path), limit) {
            Ok(spec_split::Outcome::Split(files)) => {
                for f in files {
                    println!("wrote {}", f.display());
                }
            }
            Ok(spec_split::Outcome::AlreadySplit) => println!("{path} is already split: skipped."),
            Ok(spec_split::Outcome::Fits) => println!("{path} is within {limit} characters: nothing to split."),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    if std::env::args().nth(1).as_deref() == Some("start-report") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        let sessions = match telemetry::flag(&args, "sessions") {
            Some(text) => text.parse::<f64>().ok(),
            None => Some(20.0),
        };
        let Some(sessions) = sessions.filter(|s| *s > 0.0) else {
            eprintln!("Usage: retaskable start-report -- [--sessions 20] [--project <id>]");
            std::process::exit(2);
        };
        let stats = telemetry::read_start_stats(&dir, sessions as usize, telemetry::flag(&args, "project").as_deref());
        println!("{}", telemetry::start_stats_text(&stats));
        std::process::exit(0);
    }
    // agent-settings.md section 3.3: `retaskable secret set <NAME>` / `secret reset <NAME>` / `secret list`, then exit.
    if std::env::args().nth(1).as_deref() == Some("secret") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        match retaskable_agent::secrets::cli::run(retaskable_agent::secrets::Owner::CodeAgent, &dir, env, &args) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("{e:#}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    // installers/03-the-bundle-agent-bundle.md section 3.7: a release build has no terminal, so
    // `console.log`/`info`/`debug`/`warn`/`error` go to `retaskable.log` in its log folder
    // instead, rotated at 10 MB with 3 old ones kept; a checkout logs to its terminal as before.
    // The first line names the build, and an uncaught panic is logged with its stack.
    match &build {
        Some(b) => {
            let logs_dir = release::logs_dir(b, env);
            match release::RotatingLog::open(&logs_dir) {
                Ok(log) => tracing_subscriber::fmt()
                    .with_env_filter(filter())
                    .with_ansi(false)
                    .with_writer(log)
                    .init(),
                Err(e) => {
                    tracing_subscriber::fmt()
                        .with_env_filter(filter())
                        .with_writer(retaskable_agent::terminal_menu::console::ConsoleWriter(
                            retaskable_agent::terminal_menu::console::ConsoleCapture::console(),
                        ))
                        .init();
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
        // The terminal menu keeps the console's lines in its log pane while it is up.
        None => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_writer(retaskable_agent::terminal_menu::console::ConsoleWriter(
                retaskable_agent::terminal_menu::console::ConsoleCapture::console(),
            ))
            .init(),
    }
    let mut cfg = config::load(&dir)?;
    // A project with no `baseBranch` uses its repo's default branch, found once here.
    config::resolve_base_branches(&mut cfg, config::checkout_default_branch);
    let cfg = cfg;
    // `retaskable link [production|staging|local]` (cli.ts `link`): link this computer to a
    // cloud in the terminal, then exit. A running agent picks the token up within a minute.
    if std::env::args().nth(1).as_deref() == Some("link") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(link_command(&args, &cfg, &dir, env, &version, build.as_ref()).await);
    }
    // agent-settings.md section 3.3: the saved tokens, put in this process's environment before
    // anything below spawns a session, a check or a script.
    let secrets = retaskable_agent::secrets::Secrets::for_process(&dir, env);
    secrets.apply();
    // Git's identity comes from the linked GitHub account, never an environment variable (setup-wizard.md section 2.3).
    tokio::task::spawn_blocking(retaskable_agent::git_identity::set_from_gh_account);
    // A GitHub CLI (or MinGit) fetched by Install, and Claude Code's `~/.local/bin`, are on this process's PATH from the start,
    // so the checks and sessions find them (setup-in-app.md section 5.0).
    retaskable_agent::setup_tools::use_own_if_there(&dir);
    retaskable_agent::setup_tools::use_local_bin_if_home();
    // agent-settings.md section 3.2: each computer-only setting's environment variable, read
    // here so it's logged the same way whether it came from the file or the environment.
    let lane_count = config::lanes(&cfg, env);
    config::set_retiring_project_lanes(true);
    if let Some(note) = config::retired_keys_note(&dir) {
        tracing::info!("{note}");
    }
    // agent-settings.md section 3.1: which program runs each kind of work (engines.md section
    // 3.1), looked up per project below since a project's older `engines.default`/`roles` still
    // counts until this computer saves its own choice (`legacy_choice`, `engines::engine_for`).
    let engine_choice = config::engine_choice(&cfg, env);
    retaskable_agent::tier_models::set_global(
        engine_choice.default.unwrap_or(config::Engine::Claude),
        config::tier_models(&cfg, env),
    );
    for project in &cfg.projects {
        runtime::start_project(&dir, lane_count, &engine_choice, project, env);
    }
    // agent-settings.md section 3 / computer-tags.md section 3.1: tags from the machine, with
    // machine.json's overrides and RETASKABLE_TAGS over them. Missing is fine; broken is fatal,
    // the same as config.json.
    let machine = store::MachineStore::load(&dir)?;
    // One handle per computer: the watch writes its up flag, the jobs share its one slot.
    let local = local_model::LocalModel::new(config::local_model(&cfg, env));
    // The local model as the company: every Claude session runs on it but the final reviewer (07.2-local-model.md).
    if engine_choice.default == Some(config::Engine::Local) && local.enabled() {
        retaskable_agent::engines::all_local::set_global(local.target());
    }
    let tag_list = log_runtime_settings(&cfg, &machine, &engine_choice, lane_count, env, &local);
    // agent-settings.md section 4.4: off by default, 127.0.0.1 only; on with a password, every
    // address instead, so another computer on the local network can reach the settings page.
    let network_access = network::network_access(machine.network().as_ref(), env);
    // Inside a container started with `RETASKABLE_TRUST_DOCKER_HOST=1` it is every address too, for the host's publish.
    let host = retaskable_agent::page_host::docker_trust::bind_ip(network_access.enabled, env);
    // Only this computer: the agent never listens on a public port (agent.md section 8).
    // installers/03-the-bundle-agent-bundle.md section 3.13: a Staging release build's own
    // default differs from Production's and a checkout's.
    let default_port = release::default_port(build.as_ref());
    let port = config::port(&cfg, env, default_port);
    let addr = SocketAddr::from((host, port));
    let listener = bind_with_retry(addr, BIND_RETRY_INTERVAL, BIND_RETRY_TIMEOUT)
        .await
        .with_context(|| format!("listening on {addr}"))?;
    if network_access.enabled {
        tracing::info!("The settings page is open on the network, at http://{addr}");
    }
    tracing::info!("Retaskable agent {version} on http://{addr}");
    serve(
        ServeArgs {
            dir: &dir,
            cfg: &cfg,
            version: &version,
            build: build.as_ref(),
            exe_path: exe_path.as_deref(),
            tag_list,
            network_enabled: network_access.enabled,
            port,
            default_port,
            listener,
            local,
            secrets,
        },
        env,
    )
    .await
}

/// How often [`bind_with_retry`] tries again, and how long it keeps trying before it fails.
const BIND_RETRY_INTERVAL: Duration = Duration::from_millis(250);
const BIND_RETRY_TIMEOUT: Duration = Duration::from_secs(15);

/// `TcpListener::bind`, retrying while it fails with `AddrInUse`: installers/03-the-bundle-agent-
/// bundle.md section 3.8 says a relaunched copy "waits for the port as after any restart", since
/// the copy it replaces starts it before giving up its own listening socket (the macOS/Linux
/// installers' restart and this binary's own relaunch fallback both spawn the next copy first,
/// then exit). Any other error fails at once, as before.
async fn bind_with_retry(
    addr: SocketAddr,
    retry_every: Duration,
    give_up_after: Duration,
) -> std::io::Result<tokio::net::TcpListener> {
    let started = std::time::Instant::now();
    loop {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => return Ok(listener),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && started.elapsed() < give_up_after => {
                tokio::time::sleep(retry_every).await;
            }
            Err(e) => return Err(e),
        }
    }
}

/// What [`serve`] needs to run the server, bundled so the function stays under clippy's
/// argument-count limit.
struct ServeArgs<'a> {
    dir: &'a Path,
    cfg: &'a config::ConfigFile,
    version: &'a str,
    build: Option<&'a release::Build>,
    exe_path: Option<&'a Path>,
    tag_list: tags::LiveTags,
    network_enabled: bool,
    port: u16,
    default_port: u16,
    listener: tokio::net::TcpListener,
    local: local_model::LocalModel,
    secrets: Arc<retaskable_agent::secrets::Secrets>,
}

/// Runs each cloud's outbound connector, the shared backlog's auto-link, the first-run check,
/// and the settings/health HTTP server, until the server shuts down.
async fn serve(args: ServeArgs<'_>, env: &Env) -> Result<()> {
    let ServeArgs {
        local,
        dir,
        cfg,
        version,
        build,
        exe_path,
        tag_list,
        network_enabled,
        port,
        default_port,
        listener,
        secrets,
    } = args;
    // Owned, not borrowed: the restart fallback below needs it in a thread that outlives `args`.
    let exe_path = exe_path.map(Path::to_path_buf);
    let is_release = build.is_some();
    // cloud.md section 5 / environments.md section 3.4: one outbound link to each cloud, every
    // project on it. Unlinked clouds wait quietly for `retaskable link`.
    let keychain = link::keychain(dir, env);
    if let Some(note) = link::credential_file_note(dir, env) {
        tracing::info!("{note}");
    }
    let lane_count = config::lanes(cfg, env);
    let expert_only = retaskable_agent::expert_only::LiveExpertOnly::from_config(cfg, env);
    if config::no_experts_set(cfg, env) && config::expert_only(cfg, env) {
        eprintln!("expertOnly and noExperts are both on: expert sessions only wins, and noExperts is ignored.");
    }
    let checks = runtime::setup_check_runner(env.clone());
    let view = Arc::new(agent_view(
        cfg,
        tag_list.clone(),
        version,
        env,
        dir,
        &local,
        checks.clone(),
    ));
    runtime::spawn_lane_size_pollers(&cfg.projects, &view.lane_sizes, lane_count);
    // The computer's trust level for its projects' commands (auto-projects.md section 5.2): Guarded auto asks Claude on the cheap tier.
    {
        let gates = view.item_commands.gates();
        gates.trust().set(config::trust(cfg, env));
        let work = view.work.clone();
        gates.set_auto(
            retaskable_agent::command_safety::claude_judge(env.clone(), config::cursor_models(cfg, env)),
            move |project| work.wake(project),
        );
    }
    // docs/specs/docker.md section 8: a new computer comes up paused, until someone resumes it.
    let ids: Vec<String> = view.projects.iter().map(|p| p.id.clone()).collect();
    retaskable_agent::start_paused::apply(dir, env, &ids, |project, why| {
        view.paused.set(project, Some(why.to_string()));
    });
    let http = retaskable_agent::http_client::build(Duration::from_secs(30));
    let cloud_urls = link::cloud_urls(cfg, env, build);
    let updater_slot = runtime::UpdaterSlot::default();
    // The tray, when it runs, is told to exit before a restart ends the process.
    let tray_slot: Arc<std::sync::OnceLock<tray::boot::Shutdown>> = Arc::default();
    let tray_down = tray_slot.clone();
    let exit = runtime::restart_handler(
        is_release,
        exe_path.clone(),
        updater_slot.clone(),
        cfg.projects.clone(),
        dir.to_path_buf(),
        view.restart.clone(),
        Arc::new(move || {
            if let Some(t) = tray_down.get() {
                t();
            }
        }),
    );
    runtime::announce_back(&cfg.projects, dir, &view.restart);
    let links = link::pending::Links::new(keychain.clone(), http.clone(), env, version);
    view.backlog_link.set(links.clone(), backlog::url(env));
    // Before any connector says hello: the computer's port default, build and link states.
    view.settings
        .set_context(retaskable_agent::computer_view::ComputerContext {
            default_port,
            build: build.cloned(),
            keychain: keychain.clone(),
            links: links.clone(),
        });
    // Allowed to release: asks this computer's `gh` login about each project at start and every ten minutes.
    tokio::spawn(retaskable_agent::release_gate::run(
        view.settings.gate().clone(),
        dir.to_path_buf(),
    ));
    // The store's organisation is in the agent's own cloud's ids (`cloud.url`, else retaskable.com), not the first started's.
    if let Ok(own) = link::cloud_url(cfg, env, build) {
        view.item_commands.organisations.set_primary(&own);
    }
    let connectors = link_clouds(&cloud_urls, &keychain, &http, &view, &exit, dir, version, env, &links);
    // Every one of the owner's projects is a stub here until it is cloned (eligible.rs).
    retaskable_agent::eligible::spawn(
        view.clone(),
        retaskable_agent::eligible::cloud_source(view.clone(), http.clone()),
        std::sync::Arc::new(retaskable_agent::github_pick::real_gh),
    );
    let cloud_handles: Vec<_> = cloud_urls
        .iter()
        .cloned()
        .zip(connectors.iter().map(retaskable_agent::connector::Connector::handle))
        .collect();
    runtime::spawn_setup_checks(is_release, &checks);
    let latest_checks = checks.shared();

    // The orchestrator's safety switch: off unless RETASKABLE_ORCHESTRATOR says dry, claim (runs dry until a
    // session runner exists) or runs (short runs on pieces). Read and logged once, here.
    // Where the TS agent may be listening: its default for this build, the shared default and the
    // configured port. `claim` and `runs` run dry instead while one of them answers (port guard, guard.rs).
    let guard = orchestrator::guard::PortGuard::new(
        port,
        [
            default_port,
            config::DEFAULT_PORT,
            cfg.machine.port.unwrap_or(default_port),
        ],
    );
    let bugs: std::collections::HashMap<_, _> = cfg
        .projects
        .iter()
        .filter_map(|p| {
            let link = connectors.iter().find_map(|c| c.bug_link(&p.id_or_derived()))?;
            Some((p.id_or_derived(), link))
        })
        .collect();
    let bug_version = connector::bug_link::bug_version(build, version, &std::env::current_dir().unwrap_or_default());
    // Every store call carries a short-lived access token, swapped for the refresh token (link.ts `DeviceTokens`).
    let store_tokens = Arc::new(link::DeviceTokens::new(
        backlog::url(env),
        link::BACKLOG_TARGET,
        keychain.clone(),
        retaskable_agent::http_client::build(Duration::from_secs(30)),
    ));
    view.item_commands.store.set_primary(store_tokens.clone());
    let access: Arc<dyn backlog::access::AccessTokens> = store_tokens.clone();
    let mode = orchestrator::driver::OrchestratorMode::read_and_log(env, is_release);
    let mode = orchestrator::driver::effective_mode(mode, &guard).await;
    let live = view.live.clone().with_mode(mode).with_machine_dir(dir.to_path_buf());
    let tray_sessions = live.sessions().clone();
    // The modes that run sessions of their own: asks, experts, drafts and the trial plan are built for both.
    let acts = matches!(
        mode,
        orchestrator::driver::OrchestratorMode::Claim | orchestrator::driver::OrchestratorMode::Runs
    );
    view.item_commands.set_claim(acts);
    view.item_commands
        .set_runs(mode == orchestrator::driver::OrchestratorMode::Runs);
    let runners = retaskable_agent::rollout::Runners::default();
    orchestrator::driver::spawn_all(orchestrator::driver::SpawnArgs {
        dir,
        projects: &cfg.projects,
        lane_count,
        concurrency: cfg.machine.concurrency,
        local: local.clone(),
        poll_every: std::time::Duration::from_secs(config::poll_interval_sec(cfg, env).into()),
        backlog_url: &backlog::url(env),
        access: &access,
        paused: &view.paused,
        store_paused: &view.store_paused,
        item_commands: &view.item_commands,
        work: &view.work,
        live: &live,
        guard: acts.then_some(&guard),
        machine: link::machine_name(env),
        // `health` and a claim by name are told the host of the retaskable.com this computer links to (`storeAgent` in the TS agent).
        environment: link::cloud_url(cfg, env, build)
            .ok()
            .and_then(|u| reqwest::Url::parse(&u).ok())
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default(),
        tags: tag_list.clone(),
        expert_only: expert_only.clone(),
        env: env.clone(),
        engine_choice: config::engine_choice(cfg, env),
        cursor_models: config::cursor_models(cfg, env),
        checks: latest_checks.clone(),
        bugs: bugs.clone(),
        bug_version: bug_version.clone(),
        run_starters: if mode == orchestrator::driver::OrchestratorMode::Runs {
            // One plan or look at a time on this computer: both runners hold this slot.
            let plan_or_look = orchestrator::slot::Slot::default();
            // While the local model is on, the computer runs one session at a time (07.2-local-model.md).
            retaskable_agent::engines::model_slots::set_global(
                retaskable_agent::engines::model_slots::ModelSlots::new(cfg.machine.model_concurrency)
                    .one_at_a_time(local.enabled()),
            );
            let roster = orchestrator::plan_run::Roster {
                data_dir: dir.to_path_buf(),
                projects: cfg.projects.clone(),
                choice: config::engine_choice(cfg, env),
                env: env.clone(),
                cursor_models: config::cursor_models(cfg, env),
                sessions: live.sessions().clone(),
                local: local.clone(),
            };
            vec![
                orchestrator::watch_run::WatchRuns::new() as Arc<dyn orchestrator::driver::RunStarter>,
                orchestrator::merge_run::MergeRuns::new() as Arc<dyn orchestrator::driver::RunStarter>,
                Arc::new(orchestrator::plan_run::PlanRuns::new(
                    roster.clone(),
                    plan_or_look.clone(),
                )) as Arc<dyn orchestrator::driver::RunStarter>,
                Arc::new(orchestrator::look_run::LookRuns::new(roster, plan_or_look).with_bugs(bugs, bug_version))
                    as Arc<dyn orchestrator::driver::RunStarter>,
                Arc::new(orchestrator::piece_runs::PieceStarter {
                    data_dir: dir.to_path_buf(),
                    projects: cfg.projects.clone(),
                    choice: config::engine_choice(cfg, env),
                    cursor_models: config::cursor_models(cfg, env),
                    env: env.clone(),
                    max_turns: cfg.machine.max_turns,
                    machine: link::machine_name(env),
                    sessions: live.sessions().clone(),
                    local: local.clone(),
                }) as Arc<dyn orchestrator::driver::RunStarter>,
            ]
        } else {
            Vec::new()
        },
        drafts: acts.then(|| {
            orchestrator::draft_host::ClaudeDrafts::new(
                dir.to_path_buf(),
                config::engine_choice(cfg, env),
                env.clone(),
                config::cursor_models(cfg, env),
                local.clone(),
            ) as Arc<dyn orchestrator::driver::DraftHost>
        }),
        jobs: acts.then(|| {
            orchestrator::job_host::ClaudeJobs::new(
                dir.to_path_buf(),
                config::engine_choice(cfg, env),
                env.clone(),
                config::cursor_models(cfg, env),
                local.clone(),
                live.sessions().clone(),
            ) as Arc<dyn retaskable_agent::jobs::host::JobHost>
        }),
        ci_watch: acts.then(|| {
            orchestrator::ci_watch_host::ClaudeCiWatch::new(
                config::engine_choice(cfg, env),
                env.clone(),
                config::cursor_models(cfg, env),
                local.clone(),
                live.sessions().clone(),
                cfg.machine.max_turns,
            ) as Arc<dyn orchestrator::driver::CiWatchHost>
        }),
        runners: runners.clone(),
        asks: acts.then(|| {
            orchestrator::ask_host::ClaudeAsks::new(
                dir.to_path_buf(),
                config::engine_choice(cfg, env),
                env.clone(),
                config::cursor_models(cfg, env),
                cfg.machine.budget.daily_usd,
                view.clone(),
                local.clone(),
            ) as Arc<dyn orchestrator::driver::AskHost>
        }),
        experts: acts.then(|| {
            orchestrator::expert_host::ClaudeExperts::new(
                dir.to_path_buf(),
                env.clone(),
                config::cursor_models(cfg, env),
            ) as Arc<dyn orchestrator::driver::ExpertHost>
        }),
        starter: acts.then(|| {
            orchestrator::session::ClaudeStarter::new(
                dir.to_path_buf(),
                cfg.projects.clone(),
                config::engine_choice(cfg, env),
                env.clone(),
                cfg.machine.max_turns,
                cfg.machine.max_resume_context_tokens,
                config::cursor_models(cfg, env),
                live.sessions().clone(),
                local.clone(),
            ) as Arc<dyn orchestrator::driver::SessionStarter>
        }),
        max_resume_context_tokens: cfg.machine.max_resume_context_tokens,
        expert_idle: cfg.machine.expert_idle(),
    });
    retaskable_agent::rollout::spawn_all(retaskable_agent::rollout::SpawnArgs {
        dir,
        projects: &cfg.projects,
        backlog_url: &backlog::url(env),
        access: &access,
        paused: &view.paused,
        store_paused: &view.store_paused,
        item_commands: &view.item_commands,
        machine: link::machine_name(env),
        runners: &runners,
        expert_only: &expert_only,
    });
    // deploy-requests.md section 3.2: starts only for a kind this computer can run.
    retaskable_agent::deploy_requests::spawn_all(retaskable_agent::deploy_requests::SpawnArgs {
        dir,
        projects: &cfg.projects,
        backlog_url: &backlog::url(env),
        access: &access,
        paused: &view.paused,
        store_paused: &view.store_paused,
        machine: link::machine_name(env),
        wakes: &view.work,
    });
    // backlog.md section 6.3: the store's socket keeps this computer's leases open and wakes the loops that read the
    // store on a timer (the expert queue, deploy requests, work). The timers go on without it.
    let _store_sockets =
        retaskable_agent::backlog_socket::live::spawn_all(retaskable_agent::backlog_socket::live::SpawnArgs {
            dir,
            projects: &cfg.projects,
            tokens: &store_tokens,
            wakes: &view.work,
        });
    // CI is its own process now (agent-ci.md section 1): `retaskable-ci run`, not started here.
    if let Some(b) = build {
        let cloud_url = link::cloud_url(cfg, env, build)?;
        runtime::spawn_release_updater(
            b,
            cloud_url,
            dir,
            http.clone(),
            exe_path.as_deref(),
            exit.clone(),
            &updater_slot,
        );
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let (Some(b), Some(exe)) = (build, exe_path.as_deref()) {
        runtime::register_desktop_entries(b, exe, dir, env);
    }
    let settings = Arc::new(SettingsServer::new(
        dir.to_path_buf(),
        port,
        default_port,
        network_enabled,
        env.clone(),
        telemetry::now_secs_u64,
        {
            let exit = exit.clone();
            move |code| exit(code)
        },
        keychain.clone(),
    ));
    // Add project: a new project starts paused and the agent restarts to take it (agent-settings.md section 4.7).
    let add_project = retaskable_agent::add_project::AddProject::new(dir.to_path_buf(), env.clone(), {
        let exit = exit.clone();
        move || exit(75)
    });
    // `link_project` from retaskable.com adds through the same flow.
    view.add_project.set(add_project.clone());
    settings.set_add_project(add_project);
    settings.set_saved_signal(view.settings.clone());
    settings.set_secrets(secrets.clone());
    // The Chat Agent's and CI runner's secrets, sealed under the same data key (agent-settings.md section 4.6).
    settings.set_program_keys(link::os_store(retaskable_agent::secrets::KEY_SERVICE));
    view.settings.set_secrets(secrets);
    settings.set_links(links.clone());
    settings.set_version(version);
    // A save on the settings page changes the list the next ask carries.
    {
        let (tags, expert_only, dir, env) = (tag_list.clone(), expert_only.clone(), dir.to_path_buf(), env.clone());
        let gates = view.item_commands.gates().clone();
        let mut saved = view.settings.subscribe();
        tokio::spawn(async move {
            while saved.changed().await.is_ok() {
                expert_only.reread(&dir, &env);
                // A changed trust level applies to the versions already waiting.
                if gates.trust().reread(&dir, &env) {
                    gates.sweep();
                }
                if tags.reread(&dir, &env) {
                    log_tags(&tags.get());
                }
            }
        });
    }
    // The Chat Agent and the CI runner, started when installed beside this program (docs/specs/programs.md).
    let sidecars = Arc::new(retaskable_agent::sidecars::start_all(env, dir, exe_path.as_deref()));
    {
        let (sidecars, mut saved) = (sidecars.clone(), view.settings.subscribe());
        tokio::spawn(async move {
            while saved.changed().await.is_ok() {
                sidecars.replan();
            }
        });
    }
    settings.set_status_source(StatusSource {
        view: (*view).clone(),
        started: std::time::Instant::now(),
        checks: latest_checks,
        live,
    });
    // agent-settings.md section 4.4.
    if let Err(e) = settings.open_on_first_run(is_release, link::open_url) {
        tracing::warn!("first-run settings page: {e:#}");
    }
    // docker.md section 7: in a container there is no tray or browser to open the page with, so each start prints a
    // one-time sign-in link (good once, for 5 minutes), as the CI runner's `serve` does. `docker restart` prints a new one.
    if retaskable_agent::page_host::docker_trust::enabled(env) {
        println!("Settings page, open it once with: {}", settings.settings_link());
    }
    let quit_now = Arc::new(tokio::sync::Notify::new());
    // tray.md section 4.2: Keep this computer awake comes back as it was left.
    let keep_awake = Arc::new(retaskable_agent::keep_awake::KeepAwake::new(dir));
    keep_awake.tick();
    // programs-status.md: a status file in the data folder, written every few seconds while this runs.
    let _status = {
        let (keys, urls, store_url) = (keychain.clone(), cloud_urls.clone(), backlog::url(env));
        let names: Vec<&str> = hello_settings::AGENT_ENV_VARS
            .iter()
            .copied()
            .chain(["RETASKABLE_DATA_DIR", "RETASKABLE_BACKLOG_URL"])
            .collect();
        let (env_set, projects) = (program_status::env_set(env, &names), cfg.projects.len());
        let writer = StatusWriter::new(
            &paths::code_dir(dir),
            program_status::CODE_AGENT,
            version,
            retaskable_agent::telemetry::now_ms_u64(),
        );
        let linked = program_status::LinkedCache::new(program_status::LINKED_TTL, move || {
            let held = |url: &str| matches!(keys.get(url), Ok(Some(_)));
            Linked {
                store: held(&store_url),
                cloud: Some(urls.iter().any(|u| held(u))),
            }
        });
        writer.spawn(move || {
            let mut extra = serde_json::Map::new();
            extra.insert("port".into(), port.into());
            extra.insert("projects".into(), projects.into());
            Report {
                linked: linked.get(retaskable_agent::telemetry::now_ms_u64()),
                env_set: env_set.clone(),
                extra,
                ..Report::default()
            }
        })
    };
    let (stopped_urls, stopped_keys) = (cloud_urls.clone(), keychain.clone());
    let backlog_url = backlog::url(env);
    // An install with a window links itself when the person signs in to the app (one-install.md section 3).
    if build.is_some()
        && retaskable_agent::link_beacon::has_window(exe_path.as_deref())
        && let Ok(own) = link::cloud_url(cfg, env, build)
        && let Some((_, handle)) = cloud_handles.iter().find(|(u, _)| *u == own)
    {
        let handle = handle.clone();
        tokio::spawn(retaskable_agent::link_beacon::run(
            links.clone(),
            own,
            retaskable_agent::link_beacon::file_in(dir),
            link::machine_name(env),
            move || handle.connected(),
        ));
    }
    let (backlog_links, backlog_keys, backlog_http, backlog_env) =
        (links.clone(), keychain.clone(), http.clone(), env.clone());
    let backlog_version = version.to_string();
    let tray = tray::boot::boot(tray::boot::Boot {
        args: &std::env::args().skip(1).collect::<Vec<_>>(),
        env,
        build,
        exe: exe_path.as_deref(),
        view: view.clone(),
        clouds: cloud_handles,
        links: links.clone(),
        settings: settings.clone(),
        sessions: Arc::new(move || tray_sessions.snapshot().len()),
        restart: view.restart.clone(),
        exit: exit.clone(),
        quit_now: quit_now.clone(),
        keep_awake: Some(keep_awake.clone()),
        link_backlog: Arc::new(move || {
            tokio::spawn(auto_link_backlog(
                backlog_links.clone(),
                backlog_keys.clone(),
                backlog_http.clone(),
                backlog_env.clone(),
                backlog_version.clone(),
            ));
        }),
        on_stopped: Box::new(move |why| {
            tracing::warn!("Tray: the tray stopped ({why}); running headless.");
            tracing::info!(
                "{}",
                link::links_line(&stopped_urls, &backlog_url, |url| matches!(
                    stopped_keys.get(url),
                    Ok(Some(_))
                ))
            );
        }),
    })
    .await;
    // Up (or headless): a crash from here is seen as the icon going, and in the log.
    retaskable_agent::crash_dialog::mark_up();
    if let Some(tray) = tray {
        let _ = tray_slot.set(tray);
    }
    axum::serve(
        listener,
        api::router(version.to_string(), settings).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown(quit_now))
    .await?;
    sidecars.stop().await;
    if let Some(tray) = tray_slot.get() {
        // Quit, Ctrl+C or SIGTERM: the helper is told to exit and its input closed.
        tokio::task::block_in_place(|| tray());
    }
    for c in connectors {
        c.stop(Duration::from_secs(10)).await;
    }
    // A refresh under way lands first: exiting in the middle of one loses the token the store just rotated to.
    store_tokens.settled(Duration::from_secs(5), || {}).await;
    // docs/specs/agent/07.4-stopping-and-restarting.md, `restart-cuts-sessions`: Quit cuts every
    // other session the same way a restart does (runtime::restart_handler), just on this path
    // instead, since Quit exits by returning from `main` rather than by `std::process::exit`.
    let projects = cfg.projects.clone();
    tokio::task::spawn_blocking(move || {
        // Runs the `runs` loop holds get up to 15 minutes to end first (docs/specs/pieces.md section 3.1).
        retaskable_agent::runs::RunWait::real().wait();
        retaskable_agent::process_tree::cut_all();
        retaskable_agent::shutdown::stop_other_sessions(&projects);
    })
    .await
    .ok();
    Ok(())
}

fn log_tags(tag_list: &[String]) {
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
fn log_runtime_settings(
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
fn filter() -> tracing_subscriber::EnvFilter {
    tracing_subscriber::EnvFilter::try_from_env("RETASKABLE_LOG").unwrap_or_else(|_| "info".into())
}

async fn shutdown(quit_now: Arc<tokio::sync::Notify>) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bind_with_retry_succeeds_once_the_port_frees_up() {
        let holder = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = holder.local_addr().unwrap();
        let retry =
            tokio::spawn(async move { bind_with_retry(addr, Duration::from_millis(20), Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(holder);
        let listener = retry.await.unwrap().expect("bind should succeed once the port is free");
        assert_eq!(listener.local_addr().unwrap(), addr);
    }

    #[tokio::test]
    async fn bind_with_retry_gives_up_once_the_timeout_passes() {
        let holder = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = holder.local_addr().unwrap();
        let err = bind_with_retry(addr, Duration::from_millis(10), Duration::from_millis(50))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
        drop(holder);
    }
}
