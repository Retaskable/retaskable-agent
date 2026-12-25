//! Why a read-only session's answer can't be had, in words for the log and the idea's card (a status and a message).
use crate::text::truncate;

/// A refusal with its reason: `status` is the HTTP-like code (404 no such thing, 409 anything else).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskError {
    pub status: u16,
    pub message: String,
}

impl AskError {
    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: 409,
            message: message.into(),
        }
    }

    /// The reason in a few words.
    pub fn note(&self) -> String {
        truncate(&self.message, 280)
    }
}

impl std::fmt::Display for AskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AskError {}

impl From<crate::backlog::BacklogError> for AskError {
    fn from(e: crate::backlog::BacklogError) -> Self {
        Self::conflict(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_is_a_409_with_its_message_shown_as_is() {
        let e = AskError::conflict("not ready");
        assert_eq!(e.status, 409);
        assert_eq!(e.to_string(), "not ready");
    }

    #[test]
    fn note_keeps_a_short_reason_whole_and_cuts_a_long_one_at_280_chars() {
        assert_eq!(AskError::conflict("short").note(), "short");
        let long = "é".repeat(400);
        assert_eq!(AskError::conflict(long).note().chars().count(), 280);
    }

    #[test]
    fn a_backlog_error_becomes_a_conflict_carrying_its_text() {
        let b = crate::backlog::BacklogError::Unreachable("no network".into());
        let text = b.to_string();
        let e = AskError::from(b);
        assert_eq!(e.status, 409);
        assert_eq!(e.message, text);
    }
}
