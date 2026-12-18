//! "Expert sessions only" and "No expert sessions" as the running agent holds them (agent-settings.md section 3.1): shared
//! by the orchestrator and the rollout loop, set from the config and the environment at start and read again each time
//! the settings page saves, so a change needs no restart.
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config;
use crate::env::Env;

#[derive(Default, Debug)]
struct Flags {
    only: AtomicBool,
    none: AtomicBool,
}

/// Whether this computer takes only expert sessions, and whether it takes none. Cheap to clone; every clone sees a
/// re-read.
#[derive(Clone, Default, Debug)]
pub struct LiveExpertOnly(Arc<Flags>);

impl PartialEq for LiveExpertOnly {
    fn eq(&self, other: &Self) -> bool {
        (self.get(), self.no_experts()) == (other.get(), other.no_experts())
    }
}

impl From<bool> for LiveExpertOnly {
    fn from(on: bool) -> Self {
        Self(Arc::new(Flags {
            only: AtomicBool::new(on),
            none: AtomicBool::new(false),
        }))
    }
}

impl LiveExpertOnly {
    /// Both settings as the config and the environment have them now.
    pub fn from_config(cfg: &config::ConfigFile, env: &Env) -> Self {
        Self(Arc::new(Flags {
            only: AtomicBool::new(config::expert_only(cfg, env)),
            none: AtomicBool::new(config::no_experts(cfg, env)),
        }))
    }

    /// Whether this computer takes only expert sessions.
    pub fn get(&self) -> bool {
        self.0.only.load(Ordering::SeqCst)
    }

    /// Whether this computer takes no expert sessions (never while it takes only them).
    pub fn no_experts(&self) -> bool {
        self.0.none.load(Ordering::SeqCst)
    }

    /// Reads both settings again from `config.json` in `dir` with `env` over it. Returns whether either changed; a
    /// config that won't read leaves them as they were.
    pub fn reread(&self, dir: &Path, env: &Env) -> bool {
        let Ok(cfg) = config::load(dir) else {
            return false;
        };
        let only = self.0.only.swap(config::expert_only(&cfg, env), Ordering::SeqCst) != self.get();
        let none = self.0.none.swap(config::no_experts(&cfg, env), Ordering::SeqCst) != self.no_experts();
        only || none
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reread_follows_the_file_and_the_variable_and_says_whether_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), r#"{"expertOnly": true}"#).unwrap();
        let live = LiveExpertOnly::default();
        assert!(live.reread(dir.path(), &Env::empty()));
        assert!(live.get());
        assert!(!live.reread(dir.path(), &Env::empty()), "unchanged");
        assert!(live.reread(dir.path(), &Env::from_pairs([("RETASKABLE_EXPERT_ONLY", "0")])));
        assert!(!live.get());
    }

    #[test]
    fn a_reread_follows_no_experts_and_expert_only_wins_over_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), r#"{"noExperts": true}"#).unwrap();
        let live = LiveExpertOnly::default();
        assert!(live.reread(dir.path(), &Env::empty()));
        assert!((live.no_experts(), live.get()) == (true, false));
        assert!(live.reread(dir.path(), &Env::from_pairs([("RETASKABLE_EXPERT_ONLY", "1")])));
        assert!((live.no_experts(), live.get()) == (false, true));
    }
}
