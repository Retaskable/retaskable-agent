//! GitHub's rate-limit answers, told apart from "not signed in". When an account's REST API limit is used up, `gh`
//! exits non-zero with "API rate limit exceeded for user ID ..." (HTTP 403, or 429 for the secondary limit), which
//! looks like a failed sign-in to a caller that only checks the exit code. This reads that answer, and when the limit
//! resets (`X-RateLimit-Reset` or `Retry-After` when the output has headers, else `gh api rate_limit`, which GitHub
//! doesn't count against the limit).
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

static LIMITED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)api rate limit exceeded|secondary rate limit|x-ratelimit-remaining:\s*0\b|abuse detection")
        .unwrap()
});
static RESET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)x-ratelimit-reset:\s*(\d+)").unwrap());
static RETRY_AFTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)retry-after:\s*(\d+)").unwrap());

/// Whether what `gh` said (both streams, joined) is GitHub refusing for a used-up limit.
pub fn is_limited(said: &str) -> bool {
    LIMITED.is_match(said)
}

/// When the limit resets, as Unix seconds, if the output says.
pub fn reset_in(said: &str, now: u64) -> Option<u64> {
    if let Some(reset) = RESET.captures(said).and_then(|c| c[1].parse().ok()) {
        return Some(reset);
    }
    RETRY_AFTER
        .captures(said)
        .and_then(|c| c[1].parse::<u64>().ok())
        .map(|s| now.saturating_add(s))
}

/// Unix seconds now.
pub use crate::telemetry::now_secs_u64 as now;

/// `gh api rate_limit`'s core reset time, which costs no quota. `None` when it can't be asked or answers nothing.
pub async fn ask_reset(gh: &std::path::Path) -> Option<u64> {
    let args = ["api", "rate_limit", "--jq", ".resources.core.reset"];
    crate::host_call::guard_program("gh", None, &args).ok()?;
    let child = crate::spawn::tokio_command(gh)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(20), child).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .ok()
        .filter(|&n| n > 0)
}

/// What to tell a person: the limit is used up, and when it resets when known (UTC, HH:MM).
pub fn message(reset: Option<u64>) -> String {
    let at = reset
        .and_then(|s| chrono::DateTime::from_timestamp(i64::try_from(s).ok()?, 0))
        .map(|t| t.format("%H:%M UTC").to_string());
    match at {
        Some(at) => format!("GitHub's API limit for this account is used up; it resets at {at}"),
        None => "GitHub's API limit for this account is used up; it resets within the hour".to_string(),
    }
}

/// How long until `reset`, plus a few seconds of slack, if it is still ahead.
pub fn until(reset: Option<u64>, now: u64) -> Option<Duration> {
    reset
        .filter(|&r| r > now)
        .map(|r| Duration::from_secs((r - now).saturating_add(5)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_limit_answers_and_nothing_else() {
        assert!(is_limited(
            "gh: API rate limit exceeded for user ID 42. If you reach out (HTTP 403)"
        ));
        assert!(is_limited("You have exceeded a secondary rate limit. (HTTP 429)"));
        assert!(is_limited("HTTP/2.0 403\nX-Ratelimit-Remaining: 0\n"));
        assert!(!is_limited("X-Ratelimit-Remaining: 4999"));
        assert!(!is_limited(
            "You are not logged into any GitHub hosts. Run gh auth login"
        ));
        assert!(!is_limited("HTTP 401: Bad credentials"));
    }

    #[test]
    fn the_reset_comes_from_headers() {
        assert_eq!(reset_in("X-Ratelimit-Reset: 1790000000\n", 5), Some(1790000000));
        assert_eq!(reset_in("Retry-After: 60", 1000), Some(1060));
        assert_eq!(reset_in("nothing", 1000), None);
    }

    #[test]
    fn the_message_names_the_reset_time() {
        // 2026-11-18 16:44:00 UTC
        let t = chrono::DateTime::parse_from_rfc3339("2026-11-18T16:44:00Z")
            .unwrap()
            .timestamp() as u64;
        assert_eq!(
            message(Some(t)),
            "GitHub's API limit for this account is used up; it resets at 16:44 UTC"
        );
        assert!(message(None).contains("used up"));
        assert_eq!(until(Some(100), 40), Some(Duration::from_secs(65)));
        assert_eq!(until(Some(30), 40), None);
    }

    #[test]
    fn the_limit_is_read_whatever_the_case_and_only_a_remaining_of_exactly_zero() {
        assert!(is_limited("GH: Abuse Detection mechanism triggered"));
        assert!(is_limited("x-ratelimit-remaining:0"));
        assert!(!is_limited("X-RateLimit-Remaining: 05"));
        assert!(!is_limited("X-RateLimit-Remaining: 10"));
        assert!(!is_limited(""));
    }

    #[test]
    fn an_absolute_reset_wins_over_a_retry_after_and_the_header_case_does_not_matter() {
        let both = "retry-after: 60\nx-ratelimit-reset: 1790000000\n";
        assert_eq!(reset_in(both, 1000), Some(1790000000));
        assert_eq!(reset_in("RETRY-AFTER: 0", 1000), Some(1000));
        assert_eq!(reset_in("Retry-After: soon", 1000), None);
    }

    #[test]
    fn nothing_is_waited_for_when_the_reset_is_now_or_unknown() {
        assert_eq!(until(Some(40), 40), None, "a reset that is exactly now is not ahead");
        assert_eq!(until(None, 40), None);
        assert_eq!(
            message(Some(u64::MAX)),
            message(None),
            "an unrepresentable time falls back"
        );
    }

    #[test]
    fn absurd_header_values_do_not_overflow() {
        assert_eq!(reset_in("Retry-After: 18446744073709551615", 1000), Some(u64::MAX));
        assert_eq!(until(Some(u64::MAX), 0), Some(Duration::from_secs(u64::MAX)));
    }

    #[test]
    fn a_reset_too_big_to_read_leaves_the_retry_after_to_answer() {
        let said = "X-Ratelimit-Reset: 99999999999999999999999\nRetry-After: 60\n";
        assert_eq!(reset_in(said, 1000), Some(1060));
    }
}
