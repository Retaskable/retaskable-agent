//! The binary's one-off terminal commands (`--version`, `check`, `map`, `why`, `agent-report`, `split-spec`,
//! `start-report`, `secret`): each prints its answer and gives the exit code, without starting the server. `link` is
//! in `link_command.rs`.
use std::path::Path;

use retaskable_agent::env::Env;
use retaskable_agent::{secrets, setup_check, spec_split, telemetry};

/// Runs the command `args` names, if it is one that needs no data folder. `None` for anything else.
pub(crate) async fn run_without_data_dir(args: &[String], env: &Env, version: &str) -> Option<i32> {
    let (command, rest) = args.split_first()?;
    match command.as_str() {
        // `retaskable --version` (release.ts): a release build's own version, else this crate's.
        "--version" => {
            println!("{version}");
            Some(0)
        }
        "check" => Some(check(env).await),
        // `retaskable map [--json] [--svg <file>] [--repo <dir>]` (docs/specs/app-map.md): the Map's builder by hand.
        "map" => Some(retaskable_agent::map::cli::run(rest)),
        _ => None,
    }
}

/// Runs the command `args` names, if it is one that reads or writes the data folder `dir`. `None` for anything else.
pub(crate) fn run_with_data_dir(args: &[String], env: &Env, dir: &Path) -> Option<i32> {
    let (command, rest) = args.split_first()?;
    match command.as_str() {
        // agent-telemetry.md section 5: the commands for reading the event log and the session transcripts back.
        // Each reads straight from the data dir (a release build's own, section 3.3 of the bundle spec).
        "why" => Some(why(rest, dir)),
        "agent-report" => Some(agent_report(rest, dir)),
        "start-report" => Some(start_report(rest, dir)),
        // docs/specs/agent/06.10-spec-layout.md "Splitting one".
        "split-spec" => Some(split_spec(rest)),
        // agent-settings.md section 3.3: `retaskable secret set <NAME>` / `secret reset <NAME>` / `secret list`.
        "secret" => Some(secret(rest, env, dir)),
        _ => None,
    }
}

/// `retaskable check` (first-run-check.md section 3.1, `npm run check`): prints the setup checks.
async fn check(env: &Env) -> i32 {
    let checks = setup_check::run_setup_checks(env).await;
    println!("{}", setup_check::setup_check_report(&checks));
    if setup_check::setup_checks_pass(&checks) { 0 } else { 1 }
}

fn why(args: &[String], dir: &Path) -> i32 {
    let Some(item) = telemetry::find_item(args) else {
        eprintln!("Usage: retaskable why -- <item id> [--since <ISO time | 90m | 6h | 2d>] [--project <id>]");
        return 2;
    };
    let since = match telemetry::flag(args, "since") {
        Some(text) => match telemetry::parse_since(&text, telemetry::now_ms()) {
            Some(ms) => ms,
            None => {
                eprintln!("--since {text}: give an ISO time or a span such as 90m, 6h or 2d.");
                return 2;
            }
        },
        None => 0,
    };
    let events = telemetry::read_all(dir, since, i64::MAX, telemetry::flag(args, "project").as_deref());
    println!("{}", telemetry::why_text(&events, &item));
    0
}

fn agent_report(args: &[String], dir: &Path) -> i32 {
    let hours = match telemetry::flag(args, "hours") {
        Some(text) => text.parse::<f64>().ok(),
        None => Some(24.0),
    };
    let Some(hours) = hours.filter(|h| *h > 0.0) else {
        eprintln!("Usage: retaskable agent-report -- [--hours 24] [--project <id>]");
        return 2;
    };
    let to = telemetry::now_ms();
    let from = to - (hours * 3_600_000.0) as i64;
    let events = telemetry::read_all(dir, from, to, telemetry::flag(args, "project").as_deref());
    println!("{}", telemetry::report_text(&events, from, to));
    0
}

fn start_report(args: &[String], dir: &Path) -> i32 {
    let sessions = match telemetry::flag(args, "sessions") {
        Some(text) => text.parse::<f64>().ok(),
        None => Some(20.0),
    };
    let Some(sessions) = sessions.filter(|s| *s > 0.0) else {
        eprintln!("Usage: retaskable start-report -- [--sessions 20] [--project <id>]");
        return 2;
    };
    let stats = telemetry::read_start_stats(dir, sessions as usize, telemetry::flag(args, "project").as_deref());
    println!("{}", telemetry::start_stats_text(&stats));
    0
}

fn split_spec(args: &[String]) -> i32 {
    let args: Vec<String> = args.iter().filter(|a| *a != "--").cloned().collect();
    let max = telemetry::flag(&args, "max");
    let limit = max
        .as_deref()
        .map_or(Some(40_000), |m| m.parse::<usize>().ok().filter(|n| *n > 0));
    let path = args.iter().find(|a| !a.starts_with("--") && Some(*a) != max.as_ref());
    let (Some(path), Some(limit)) = (path, limit) else {
        eprintln!("Usage: retaskable split-spec -- docs/specs/<name>.md [--max 40000]");
        return 2;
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
            return 1;
        }
    }
    0
}

fn secret(args: &[String], env: &Env, dir: &Path) -> i32 {
    match secrets::cli::run(secrets::Owner::CodeAgent, dir, env, args) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}
