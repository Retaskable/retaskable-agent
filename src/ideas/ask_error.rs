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
