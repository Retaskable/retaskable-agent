//! What the computer's trust level does with a version that waits (auto-projects.md section 5.2): Full auto approves it at
//! once, Guarded auto has one cheap Claude call judge it (`command_safety`) and approves it only when every command is
//! safe, and Ask each time leaves it to the owner. A version that stays waiting carries the reason, shown wherever it is
//! shown. Each automatic approval is a log line with the level, the verdict and the why, never the command text.
use std::sync::Arc;

use super::CommandGates;
use crate::command_safety::{self, Judge, Verdict};
use crate::trust::Trust;

/// What Guarded auto needs: the judge, and a way to wake a project's loop once its commands are approved.
pub struct Auto {
    pub judge: Judge,
    pub wake: Arc<dyn Fn(&str) + Send + Sync>,
}

/// Why Guarded auto could not judge, in the words shown with the waiting version.
fn could_not_judge(reason: &str) -> String {
    format!("Claude could not check these commands ({reason}), so they wait for you.")
}

impl CommandGates {
    /// Set once at start: the judge Guarded auto asks, and what wakes a project after an automatic approval. Until set,
    /// Guarded auto leaves a version waiting.
    pub fn set_auto(&self, judge: Judge, wake: impl Fn(&str) + Send + Sync + 'static) {
        let _ = self.4.set(Auto {
            judge,
            wake: Arc::new(wake),
        });
    }

    /// The level now: the hello's `trust`, and what [`CommandGates::auto`] follows.
    pub fn trust(&self) -> &crate::trust::LiveTrust {
        &self.3
    }

    /// Applies the trust level to `project`'s waiting version, if any: Full auto approves it now; Guarded auto starts the
    /// judgement (once per version) in the background; Ask each time does nothing.
    pub fn auto(&self, project: &str) {
        let level = self.3.get();
        if level == Trust::Ask {
            return;
        }
        let version = {
            let mut gates = self.lock();
            let Some(g) = gates.get_mut(project) else { return };
            let Some(version) = g.allowing.pending.as_ref().map(|p| p.version) else {
                return;
            };
            if level == Trust::Guarded {
                if self.4.get().is_none() || g.judged == Some(version) {
                    return;
                }
                g.judged = Some(version);
            }
            version
        };
        match level {
            Trust::Full => self.approve_auto(project, version, level, None),
            _ => self.spawn_judgement(project, version),
        }
    }

    /// [`CommandGates::auto`] over every project with a version waiting: the level was changed, and a version Guarded auto
    /// has already judged is judged again.
    pub fn sweep(&self) {
        let waiting: Vec<String> = {
            let mut gates = self.lock();
            gates
                .iter_mut()
                .filter(|(_, g)| g.allowing.pending.is_some())
                .map(|(id, g)| {
                    g.judged = None;
                    id.clone()
                })
                .collect()
        };
        for project in waiting {
            self.auto(&project);
        }
    }

    fn spawn_judgement(&self, project: &str, version: u64) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.forget_judgement(project, version);
            return;
        };
        let (gates, project) = (self.clone(), project.to_string());
        runtime.spawn(async move { gates.judge_waiting(&project, version).await });
    }

    fn forget_judgement(&self, project: &str, version: u64) {
        if let Some(g) = self.lock().get_mut(project)
            && g.judged == Some(version)
        {
            g.judged = None;
        }
    }

    /// Guarded auto for `project`'s waiting `version`: one judge call, then approval when every command is safe. Otherwise
    /// it stays waiting with the verdict's why (or why there is none), and the snapshot says so. A version that was
    /// replaced or approved meanwhile, or a level changed away from Guarded auto, is left alone.
    pub async fn judge_waiting(&self, project: &str, version: u64) {
        let lines = {
            let gates = self.lock();
            match gates.get(project).and_then(|g| g.allowing.pending.as_ref()) {
                Some(p) if p.version == version => p.lines.clone(),
                _ => return,
            }
        };
        let Some(auto) = self.4.get() else {
            return self.forget_judgement(project, version);
        };
        let verdict = match command_safety::prompt(&lines) {
            None => Ok(Verdict {
                safe: true,
                why: "Nothing new or changed to run.".to_string(),
            }),
            Some(Err(e)) => Err(format!("{e:#}")),
            Some(Ok(prompt)) => (auto.judge)(prompt).await.and_then(command_safety::parse),
        };
        if self.3.get() != Trust::Guarded {
            // The owner changed the level while it ran: Full auto's sweep approved it, Ask each time leaves it to them.
            return self.forget_judgement(project, version);
        }
        match verdict {
            Ok(v) if v.safe => self.approve_auto(project, version, Trust::Guarded, Some(&v)),
            Ok(v) => {
                tracing::info!(
                    "{project}: commands version {version} left waiting under Guarded auto: unsafe, {}",
                    v.why
                );
                self.set_why(project, version, v.why);
            }
            Err(reason) => {
                tracing::warn!("{project}: commands version {version} left waiting: the safety check failed: {reason}");
                self.set_why(project, version, could_not_judge(&reason));
            }
        }
    }

    fn set_why(&self, project: &str, version: u64, why: String) {
        if let Some(g) = self.lock().get_mut(project) {
            g.why = Some((version, crate::text::truncate(&why, 500)));
        }
        self.1.send_modify(|n| *n += 1);
    }

    /// Approves `version` as the level does, and records it: the log line carries the level, the verdict and its why.
    fn approve_auto(&self, project: &str, version: u64, level: Trust, verdict: Option<&Verdict>) {
        if self.approve(project, version).is_err() {
            return;
        }
        match verdict {
            Some(v) => tracing::info!(
                "{project}: commands version {version} approved automatically under Guarded auto: safe={} why={}",
                v.safe,
                v.why
            ),
            None => tracing::info!(
                "{project}: commands version {version} approved automatically under {} auto",
                level.name()
            ),
        }
        if let Some(auto) = self.4.get() {
            (auto.wake)(project);
        }
    }
}
