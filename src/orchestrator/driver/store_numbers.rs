//! What a project takes from the store beyond its tasks: the numbers of `health`'s `tuning` (pools-on-server.md section 14.6)
//! and the settings it holds a default for, from `settings_get`'s `effective` (section 18.5: round caps, scout lines, code gates,
//! `cursorMaxMinutes`, Expert helpers), and the saved `lighthouse` and `scan` settings the jobs run from.
//! The agent holds none of its own: until the store has sent its numbers nothing that needs one starts (fail closed).
use super::project::ProjectLoop;
use crate::store_tuning::StoreTuning;

impl ProjectLoop {
    /// The numbers of the store's last `health` answer (`None`: it carried none): laid over the project the flows read, and
    /// over `file_project` so the next pass's allowed commands keep them.
    pub(super) fn take_store_tuning(&mut self, tuning: Option<StoreTuning>) {
        self.project.tuning.store = tuning;
        self.file_project.tuning.store = tuning;
    }

    /// Whether the store's numbers are known: what is started, resumed or stepped needs them.
    pub(super) fn has_store_numbers(&self) -> bool {
        self.project.tuning.store.is_some() && self.effective.is_some()
    }

    /// Lays the store's `effective` settings over `project`: the round caps, the scout lines, the code gates, the Cursor minutes and
    /// the Expert helpers have no other source (`file_project` carries none of them).
    pub(super) fn lay_effective(&mut self) {
        self.project.agent_ci = self.agent_ci;
        if let Some(e) = &self.effective {
            e.lay(&mut self.project);
        }
        // The switches and pages saved on the site win over config.json's: the store sends the jobs from them, so a
        // computer reading only its file would refuse each one. A section it can't read is off.
        if let Some(v) = self.settings_values.get("lighthouse").filter(|v| v.is_object()) {
            self.project.lighthouse = serde_json::from_value(v.clone()).unwrap_or_default();
        }
        if let Some(v) = self.settings_values.get("scan").filter(|v| v.is_object()) {
            self.project.scan = serde_json::from_value(v.clone()).unwrap_or_default();
        }
    }
}
