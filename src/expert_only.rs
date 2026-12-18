//! "Expert sessions only" as the running agent holds it (agent-settings.md section 3.1): one flag shared by the
//! orchestrator and the rollout loop, set from the config and the environment at start and read again each time the
//! settings page saves, so a change needs no restart.
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config;
use crate::env::Env;

/// Whether this computer takes only expert sessions. Cheap to clone; every clone sees a re-read.
#[derive(Clone, Default, Debug)]
pub struct LiveExpertOnly(Arc<AtomicBool>);

impl PartialEq for LiveExpertOnly {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl From<bool> for LiveExpertOnly {
    fn from(on: bool) -> Self {
        Self(Arc::new(AtomicBool::new(on)))
    }
}

impl LiveExpertOnly {
    pub fn get(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Reads the setting again from `config.json` in `dir` with `env` over it. Returns whether it changed; a config that
    /// won't read leaves it as it was.
    pub fn reread(&self, dir: &Path, env: &Env) -> bool {
        let Ok(cfg) = config::load(dir) else {
            return false;
        };
        self.0.swap(config::expert_only(&cfg, env), Ordering::SeqCst) != self.get()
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
}
