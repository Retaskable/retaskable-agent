//! The passes that aren't about an item, run in `claim` mode (from `schedule`) and in `runs` mode (from
//! `run_passes`): the chat's asks, expert sessions, a person's Build this and drafts. What decides where they run is [`Machine::acts`], and
//! what they count against `concurrency` is [`Machine::sessions`].
use std::panic::AssertUnwindSafe;
use std::time::Instant;

use futures_util::FutureExt;

use super::panic::panic_message;
use super::{Machine, Shared};
use crate::engines::start_rules::engines_out;
use crate::engines::{Role, engine_for, program_of};

impl Machine {
    /// Sessions running now that no pass counts itself (asks, drafts and experts count theirs): the
    /// claim starter's, and the live runs that hold a session. A watch run polls and a merge run only calls `gh`,
    /// so neither takes a slot.
    pub(super) fn sessions(&self) -> u32 {
        let claimed = self.starter.as_ref().map_or(0, |s| s.active());
        let runs: u32 = (self.projects.iter()).map(|lp| lp.run_loop.runs().sessions()).sum();
        // A job that runs a session holds a slot while it does.
        let jobs = self.projects.iter().filter(|lp| lp.jobs.session_running()).count() as u32;
        claimed + runs + jobs
    }

    /// Answers the chat's asks for the `on` projects. Asks have a person waiting: they take their slots first, never
    /// wait for one, and count toward `concurrency`. A pause holds new ones back, not the ones running.
    pub(super) async fn ask_passes(&mut self, on: &[bool], paused: &[bool], stopping: bool, slots: &mut u32) {
        let Some(host) = self.asks.clone() else { return };
        *slots = slots.saturating_sub(self.projects.iter_mut().map(super::project::ProjectLoop::asking).sum());
        for (i, (&on, &paused)) in on.iter().zip(paused).enumerate() {
            self.hear_experts().await;
            let lp = &mut self.projects[i];
            if on {
                let shared = Shared {
                    links: &self.links,
                    local: &self.local,
                    own_failure: &mut self.own_failure,
                    claude_signed_out_until: &mut self.claude_signed_out_until,
                    engine_limits: &mut self.engine_limits,
                    stopping,
                };
                lp.ask_pass(paused, &self.pool, slots, &host, &shared).await;
            }
        }
    }

    /// Takes the site's Add spec and Build this rows, written up as drafts in the store, for the `on` projects. A pause
    /// holds them back, and no session slot is used.
    pub(super) async fn wanted_passes(&mut self, on: &[bool], paused: &[bool], stopping: bool) {
        if !self.wanted {
            return;
        }
        for (i, (&on, &paused)) in on.iter().zip(paused).enumerate() {
            self.hear_experts().await;
            let lp = &mut self.projects[i];
            if on {
                let shared = Shared {
                    links: &self.links,
                    local: &self.local,
                    own_failure: &mut self.own_failure,
                    claude_signed_out_until: &mut self.claude_signed_out_until,
                    engine_limits: &mut self.engine_limits,
                    stopping,
                };
                lp.read_pass(&self.links).await;
                lp.project_pass(&self.pool, &self.links).await;
                lp.wanted_pass(paused, &self.work, &self.links, stopping, &shared).await;
            }
        }
    }

    /// Carries out the expert commands that came in since the lap began, so a person waits for the step in hand and not for
    /// the whole lap (every project's polling, over a minute on a busy computer). Called between projects; nothing to do,
    /// and no store call, with no command waiting. A project not read yet since the start waits for the lap: its held
    /// items aren't back on their lanes. A panic costs this call only.
    pub(super) async fn hear_experts(&mut self) {
        let Some(host) = self.experts.clone() else { return };
        for i in 0..self.projects.len() {
            let lp = &self.projects[i];
            if !self.links.item_commands.has_experts(&lp.id) || lp.backlog_items.is_none() || !self.acts(lp) {
                continue;
            }
            let claims = self.claims(lp);
            self.projects[i].takes_tasks = claims;
            let stopping = self.stopping() || (!claims && crate::runs::winding_down());
            let shared = Shared {
                links: &self.links,
                local: &self.local,
                own_failure: &mut self.own_failure,
                claude_signed_out_until: &mut self.claude_signed_out_until,
                engine_limits: &mut self.engine_limits,
                stopping,
            };
            let pass = self.projects[i].expert_pass(&mut self.pool, &host, &shared);
            if let Err(panic) = AssertUnwindSafe(pass).catch_unwind().await {
                tracing::error!("orchestrator: an expert command panicked: {}", panic_message(&*panic));
            }
        }
    }

    /// The watches and merges of this computer's own Direct Drive tickets, on each project it takes no other work for
    /// (`held`). The others ask for them with the rest of their runs. The store's own pause still holds them.
    pub(super) async fn drive_passes(&mut self, held: &[bool], stopping: bool) {
        if stopping || self.experts.is_none() {
            return;
        }
        for (lp, _) in self.projects.iter_mut().zip(held).filter(|(_, held)| **held) {
            if lp.mode != super::mode::OrchestratorMode::Runs {
                continue;
            }
            let shared = Shared {
                links: &self.links,
                local: &self.local,
                own_failure: &mut self.own_failure,
                claude_signed_out_until: &mut self.claude_signed_out_until,
                engine_limits: &mut self.engine_limits,
                stopping,
            };
            lp.see_drives_through(&mut self.pool, &self.run_starters, &shared, Instant::now())
                .await;
        }
    }

    /// Runs the expert sessions of the `on` projects. A person is in them: their turns take slots too, and a pause
    /// doesn't hold them back.
    pub(super) async fn expert_passes(&mut self, on: &[bool], stopping: bool, slots: &mut u32) {
        let Some(host) = self.experts.clone() else { return };
        if let Some(lp) = self.projects.first() {
            lp.live.set_added_lane(Some(self.pool.added_lane()));
        }
        *slots = slots.saturating_sub(self.projects.iter().map(super::project::ProjectLoop::experting).sum());
        for (lp, &on) in self.projects.iter_mut().zip(on) {
            if on {
                let shared = Shared {
                    links: &self.links,
                    local: &self.local,
                    own_failure: &mut self.own_failure,
                    claude_signed_out_until: &mut self.claude_signed_out_until,
                    engine_limits: &mut self.engine_limits,
                    stopping,
                };
                lp.expert_pass(&mut self.pool, &host, &shared).await;
            }
        }
    }

    /// Claims and lands the spec drafts of the `on` projects. Drafts jump the queue, so they take their slots before
    /// any item is planned, and count toward `concurrency`. A pause holds new drafts back, not landing one.
    pub(super) async fn draft_passes(&mut self, on: &[bool], paused: &[bool], stopping: bool, slots: &mut u32) {
        let Some(host) = self.drafts.clone() else { return };
        *slots = slots.saturating_sub(
            self.projects
                .iter_mut()
                .filter_map(|lp| lp.drafting().then_some(()))
                .count() as u32,
        );
        let lanes = self.pool.rules().lanes;
        for (i, (&on, &paused)) in on.iter().zip(paused).enumerate() {
            self.hear_experts().await;
            let lp = &mut self.projects[i];
            if !on {
                continue;
            }
            let shared = Shared {
                links: &self.links,
                local: &self.local,
                own_failure: &mut self.own_failure,
                claude_signed_out_until: &mut self.claude_signed_out_until,
                engine_limits: &mut self.engine_limits,
                stopping,
            };
            // A paused project still tells the store how its drafts ended.
            lp.resume_final_reports(&shared).await;
            if !paused {
                lp.understand_pass(&host, &shared).await;
                lp.map_pass(&host, &shared).await;
                lp.draft_pass(slots, &host, &shared, lanes).await;
            }
            lp.land_drafts(&host, &shared, self.merge_wait, lanes).await;
            let drafting = lp.drafting().then(|| lp.draft.as_ref().map(|d| d.id.clone())).flatten();
            lp.live.set_drafting(&lp.id, drafting);
        }
    }

    /// The CI watcher and the Fix button's rows, for the `on` projects: no session slot, and a pause doesn't hold the
    /// watcher back; the store names the one computer that looks. In `runs` mode a project is on only once a read of
    /// its backlog went through, since the board's branches come from it.
    pub(super) async fn ci_passes(&mut self, on: &[bool], paused: &[bool], stopping: bool) {
        let Some(host) = self.ci_watch.clone() else { return };
        let now = std::time::Instant::now();
        for (i, (&on, &paused)) in on.iter().zip(paused).enumerate() {
            self.hear_experts().await;
            let lp = &mut self.projects[i];
            if on {
                let token = self.links.store_token().await.ok().flatten();
                // Judging and reruns go on through a pause; a fix session or a push of main doesn't (the store asks again).
                let out = engines_out(&self.engine_limits, self.claude_signed_out_until, now);
                let engine = program_of(engine_for(
                    &self.links.engine_choice,
                    lp.project.engines.as_ref(),
                    Role::Implementer,
                    None,
                ));
                let hold = paused || out.contains(&engine);
                lp.ci_pass(&host, self.runners.is_runner(&lp.id), token, stopping, hold, now);
                // The Fix button's rows: only the runner takes them, and not while paused or signed out.
                let shared = Shared {
                    links: &self.links,
                    local: &self.local,
                    own_failure: &mut self.own_failure,
                    claude_signed_out_until: &mut self.claude_signed_out_until,
                    engine_limits: &mut self.engine_limits,
                    stopping,
                };
                lp.fix_pass(&host, self.runners.flag(&lp.id), paused, &self.work, &shared)
                    .await;
            }
        }
    }

    /// A person's Merge into main, for the `on` projects: no session, so no slot, and a pause doesn't hold it back.
    /// What a row names is the handler's: an item is claimed by name only where items are held (`claim` mode).
    pub(super) async fn merge_passes(&mut self, on: &[bool], stopping: bool) {
        let Some(host) = self.merge_host.clone() else { return };
        for (i, &on) in on.iter().enumerate() {
            self.hear_experts().await;
            let lp = &mut self.projects[i];
            if on {
                let shared = Shared {
                    links: &self.links,
                    local: &self.local,
                    own_failure: &mut self.own_failure,
                    claude_signed_out_until: &mut self.claude_signed_out_until,
                    engine_limits: &mut self.engine_limits,
                    stopping,
                };
                lp.merge_pass(&host, &shared).await;
            }
        }
    }

    /// A person's Open PR to main, for the `on` projects: no session, so no slot, and a pause doesn't hold it back.
    pub(super) async fn main_pr_passes(&mut self, on: &[bool], stopping: bool) {
        let Some(host) = self.main_pr_host.clone() else { return };
        for (i, &on) in on.iter().enumerate() {
            self.hear_experts().await;
            let lp = &mut self.projects[i];
            if on {
                let shared = Shared {
                    links: &self.links,
                    local: &self.local,
                    own_failure: &mut self.own_failure,
                    claude_signed_out_until: &mut self.claude_signed_out_until,
                    engine_limits: &mut self.engine_limits,
                    stopping,
                };
                lp.main_pr_pass(&host, &shared).await;
            }
        }
    }
}
