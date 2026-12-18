//! The plan's `run` command (spec 06.11, rule 7): it prints one JSON line last on stdout, such as
//! `{"cpuPct": 35, "memMb": 180}`. A command that fails, times out or prints no such line measures nothing: its
//! limits are unmeasured, and the plan does not fail for it.
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use super::model::{CODE_KEYS, KEYS};

/// The longest a `run` command may take.
pub const TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The numbers on the last non-empty line of `output`, when it is a JSON object: only the resource keys with a
/// finite number of at least 0 (the code keys are the diff's, never the command's). `None` when the line is not one.
pub fn parse_line(output: &str) -> Option<BTreeMap<String, f64>> {
    let line = output.lines().rev().map(str::trim).find(|l| !l.is_empty())?;
    let object = serde_json::from_str::<serde_json::Value>(line).ok()?;
    let object = object.as_object()?;
    let numbers: BTreeMap<String, f64> = KEYS
        .iter()
        .filter(|k| !CODE_KEYS.contains(k))
        .filter_map(|k| Some((k.to_string(), object.get(*k)?.as_f64()?)))
        .filter(|(_, n)| n.is_finite() && *n >= 0.0)
        .collect();
    (!numbers.is_empty()).then_some(numbers)
}

/// What a finished command measured: the numbers when it exited 0 in time and printed them.
pub fn measured(exit_code: i32, timed_out: bool, output: &str) -> BTreeMap<String, f64> {
    if exit_code != 0 || timed_out {
        return BTreeMap::new();
    }
    parse_line(output).unwrap_or_default()
}

/// Runs `command` in `dir` the way the project's checks run (its own process tree, a time limit). Never an error: a
/// command that cannot start measures nothing.
pub fn run(command: &str, dir: &Path, timeout: Duration) -> BTreeMap<String, f64> {
    if command.trim().is_empty() || command.contains('\n') {
        return BTreeMap::new();
    }
    match crate::proc::run_command_with_timeout(command, dir, timeout) {
        Ok((code, output, timed_out)) => measured(code, timed_out, &output),
        Err(e) => {
            tracing::warn!("the plan's run command couldn't start: {e:#}");
            BTreeMap::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_line_is_the_json() {
        let out = "building...\nwarming up\n{\"cpuPct\": 35, \"memMb\": 180.5}\n\n";
        let m = parse_line(out).unwrap();
        assert_eq!((m["cpuPct"], m["memMb"]), (35.0, 180.5));
    }

    #[test]
    fn code_keys_unknown_keys_and_non_numbers_are_ignored() {
        let m = parse_line("{\"lines\": 1, \"deps\": 5, \"bogus\": 2, \"ms\": \"fast\", \"kb\": -4, \"gpuPct\": 12}")
            .unwrap();
        assert_eq!(m.keys().collect::<Vec<_>>(), ["gpuPct"]);
    }

    #[test]
    fn no_json_line_measures_nothing() {
        for out in [
            "",
            "\n\n",
            "done",
            "[1,2]",
            "{\"cpuPct\": 3}\ndone",
            "{\"lines\": 3}",
            "{}",
            "{\"memMb\": null}",
        ] {
            assert!(parse_line(out).is_none(), "{out:?}");
        }
    }

    #[test]
    fn a_failed_or_timed_out_run_measures_nothing() {
        let out = "{\"memMb\": 10}";
        assert_eq!(measured(0, false, out)["memMb"], 10.0);
        assert!(measured(1, false, out).is_empty());
        assert!(measured(0, true, out).is_empty());
        assert!(measured(0, false, "no json").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_real_command_is_run_in_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let m = run(
            "echo hello; echo '{\"memMb\": 42}'",
            dir.path(),
            Duration::from_secs(20),
        );
        assert_eq!(m["memMb"], 42.0);
        assert!(run("exit 3", dir.path(), Duration::from_secs(20)).is_empty());
        assert!(run("", dir.path(), Duration::from_secs(20)).is_empty());
        assert!(run("echo 1\necho 2", dir.path(), Duration::from_secs(20)).is_empty());
    }
}
