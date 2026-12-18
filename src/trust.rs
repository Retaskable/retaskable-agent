//! The computer's trust level for its owner's project commands (auto-projects.md section 5.2): how a new or changed
//! version of a project's commands comes to run. Shared by the approval gate and the hello, set from the config and the
//! environment at start and read again each time the settings page or `set_trust` saves, so a change needs no restart.
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::config;
use crate::env::Env;

/// What happens to a command version that waits for the owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trust {
    /// "Full auto": a waiting version is approved at once.
    Full,
    /// "Guarded auto" (the default): one cheap Claude call judges the version; all safe approves it.
    #[default]
    Guarded,
    /// "Ask each time": the version waits for the owner's Approve.
    Ask,
}

impl Trust {
    /// The word `config.json`, `RETASKABLE_TRUST`, `set_trust` and the hello use.
    pub fn name(self) -> &'static str {
        match self {
            Trust::Full => "full",
            Trust::Guarded => "guarded",
            Trust::Ask => "ask",
        }
    }

    /// `full`, `guarded` or `ask`, in any case and with spaces around; anything else is `None`.
    pub fn parse(word: &str) -> Option<Trust> {
        [Trust::Full, Trust::Guarded, Trust::Ask]
            .into_iter()
            .find(|t| t.name().eq_ignore_ascii_case(word.trim()))
    }

    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(code: u8) -> Trust {
        match code {
            0 => Trust::Full,
            2 => Trust::Ask,
            _ => Trust::Guarded,
        }
    }
}

/// The level as the running agent holds it. Cheap to clone; every clone sees a re-read.
#[derive(Clone, Debug)]
pub struct LiveTrust(Arc<AtomicU8>);

impl Default for LiveTrust {
    fn default() -> Self {
        Self::from(Trust::default())
    }
}

impl From<Trust> for LiveTrust {
    fn from(t: Trust) -> Self {
        Self(Arc::new(AtomicU8::new(t.code())))
    }
}

impl LiveTrust {
    /// The level as the config and the environment have it now.
    pub fn from_config(cfg: &config::ConfigFile, env: &Env) -> Self {
        Self::from(config::trust(cfg, env))
    }

    pub fn get(&self) -> Trust {
        Trust::from_code(self.0.load(Ordering::SeqCst))
    }

    pub fn set(&self, t: Trust) {
        self.0.store(t.code(), Ordering::SeqCst);
    }

    /// Reads the level again from `config.json` in `dir` with `env` over it. Returns whether it changed; a config
    /// that won't read leaves it as it was.
    pub fn reread(&self, dir: &Path, env: &Env) -> bool {
        let Ok(cfg) = config::load(dir) else {
            return false;
        };
        self.0.swap(config::trust(&cfg, env).code(), Ordering::SeqCst) != self.get().code()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reread_follows_the_file_and_the_variable_and_says_whether_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), r#"{"trust": "ask"}"#).unwrap();
        let live = LiveTrust::default();
        assert_eq!(live.get(), Trust::Guarded);
        assert!(live.reread(dir.path(), &Env::empty()));
        assert_eq!(live.get(), Trust::Ask);
        assert!(!live.reread(dir.path(), &Env::empty()), "unchanged");
        assert!(live.reread(dir.path(), &Env::from_pairs([("RETASKABLE_TRUST", "full")])));
        assert_eq!(live.get(), Trust::Full);
    }

    #[test]
    fn the_words_parse_in_any_case_and_nothing_else_does() {
        assert_eq!(Trust::parse(" Full "), Some(Trust::Full));
        assert_eq!(Trust::parse("GUARDED"), Some(Trust::Guarded));
        assert_eq!(Trust::parse("ask"), Some(Trust::Ask));
        assert_eq!(Trust::parse("yolo"), None);
    }
}
