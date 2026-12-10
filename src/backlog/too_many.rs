//! A `429` from the store and the wait its `Retry-After` names.
use super::BacklogError;

/// What a `429`'s message carries of the store's `Retry-After` (seconds), so the wait reaches whoever asked.
const RETRY_AFTER_MARK: &str = " (retry after ";

impl BacklogError {
    /// A `429` with the wait the store's `Retry-After` header named, if it named one.
    pub fn too_many(message: &str, retry_after: Option<std::time::Duration>) -> Self {
        Self::too_many_coded(None, message, retry_after)
    }

    /// [`Self::too_many`] that keeps the `error` code the store said it with (`rate_limited`), so the wait is read from
    /// the store's own 429, which carries a code, as well as from the proxy's, which does not.
    pub fn too_many_coded(code: Option<String>, message: &str, retry_after: Option<std::time::Duration>) -> Self {
        let message = match retry_after {
            Some(w) => format!("{message}{RETRY_AFTER_MARK}{}s)", w.as_secs()),
            None => message.to_string(),
        };
        BacklogError::BadAnswer {
            status: 429,
            code,
            message,
        }
    }

    /// How long the store asked to wait before asking again: the `Retry-After` of a `429`.
    pub fn retry_after(&self) -> Option<std::time::Duration> {
        let BacklogError::BadAnswer {
            status: 429, message, ..
        } = self
        else {
            return None;
        };
        let rest = &message[message.rfind(RETRY_AFTER_MARK)? + RETRY_AFTER_MARK.len()..];
        rest.strip_suffix("s)")?
            .parse()
            .ok()
            .map(std::time::Duration::from_secs)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn bad(status: u16, message: &str) -> BacklogError {
        BacklogError::BadAnswer {
            status,
            code: None,
            message: message.into(),
        }
    }

    #[test]
    fn the_wait_survives_the_round_trip_in_whole_seconds() {
        let e = BacklogError::too_many("slow down", Some(Duration::from_millis(7_900)));
        assert_eq!(e.retry_after(), Some(Duration::from_secs(7)));
        assert!(matches!(
            e,
            BacklogError::BadAnswer {
                status: 429,
                code: None,
                ..
            }
        ));
    }

    #[test]
    fn no_wait_named_leaves_the_message_alone_and_no_wait_to_read() {
        let e = BacklogError::too_many("slow down", None);
        assert!(matches!(&e, BacklogError::BadAnswer { message, .. } if message == "slow down"));
        assert_eq!(e.retry_after(), None);
    }

    #[test]
    fn the_store_code_is_kept() {
        let e = BacklogError::too_many_coded(Some("rate_limited".into()), "no", Some(Duration::from_secs(3)));
        assert_eq!(e.code(), Some("rate_limited"));
        assert_eq!(e.retry_after(), Some(Duration::from_secs(3)));
    }

    #[test]
    fn only_a_429_has_a_wait() {
        assert_eq!(bad(503, "down (retry after 5s)").retry_after(), None);
        assert_eq!(BacklogError::Unreachable("(retry after 5s)".into()).retry_after(), None);
    }

    #[test]
    fn a_garbled_wait_is_none_and_the_last_mark_wins() {
        assert_eq!(bad(429, "x (retry after soon)").retry_after(), None);
        assert_eq!(bad(429, "x (retry after -4s)").retry_after(), None);
        assert_eq!(bad(429, "x (retry after 5s) more").retry_after(), None);
        let nested = BacklogError::too_many("x (retry after 1s)", Some(Duration::from_secs(9)));
        assert_eq!(nested.retry_after(), Some(Duration::from_secs(9)));
    }
}
