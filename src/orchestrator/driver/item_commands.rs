//! Item commands the loop carries out on its pass (agent/09-web-ui.md section 9.3). The connector's thread
//! only queues them ([`crate::view::ItemCommands`]); the state moves here, in plain code.
//!
//! **Continue** on an item that is `needs_human` in `runs`: an item in any other state, or unknown here, has
//! its command dropped and logged. With nothing on a branch to carry on from (`triage::schedule::nothing_to_continue`)
//! the item starts over, as **Start over** does. Otherwise it waits for a free lane, then `ItemRun::resume_from_needs_human`
//! (or `resume_past_slice_limit` at the slice limit) clears its rounds and the implementer starts on the existing
//! branch with the notes as its prompt (`Launch::Continuing`, the lane reused as it is). With no notes it goes
//! back to `checking`, so its checks run again.
//!
//! **Playtest** (`playtest-answer-command`) on an item that is `awaiting_playtest` in `runs` (`playtests: "on"`,
//! agent/06.4-playtests.md): an item in any other state, or unknown here, has its command dropped and logged. A pass
//! is `ItemRun::playtest_finished` (`Passed`), so the item goes to `merging` and no session starts. A fail raises
//! `review_rounds`: past `max_review_rounds` the item is `needs_human`; otherwise it waits for a lane (`playtest_fails`),
//! then the implementer resumes on the existing branch (`Launch::Continuing`) with the person's notes as its message
//! (a short line saying they found a problem when the notes are blank, and what they were asked to check when the item's
//! record kept it). An item parked for its try-out is claimed back by name first (`claim_one`, `parking.rs`): a refusal for
//! good drops the answer, a store that can't be asked leaves it waiting. An item with no lane takes one and starts a new
//! session on its pushed branch (the picking-up prompt). This agent doesn't send the on-branch `tryout_add` row, so there is no
//! store row to record the answer on and `tryout_result` isn't called on this path.
//!
//! **Start over** (`retry`) on a `needs_human` item (agent/09-web-ui.md section 9.3) waits for a free lane, then
//! lets go of the old work ([`SessionStarter::abandon`]: `gh pr close`, or the branch dropped when there is no PR; a
//! merged slice is never touched), bumps the item's attempt, clears its rounds (`resume_from_needs_human`) and starts
//! a fresh implementer on the new branch (`…-s<slice>-r<attempt>`, prepared from `origin/<base>`), the notes in its
//! first prompt. If the old work can't be let go of, the item stays as it is.
//!
//! Claude's own decisions (`triage_run.rs`) are queued here too, marked in `claude_pending`: a person's Continue, Start
//! over or Skip for the item drops Claude's, and one waiting for a lane stays `claudeOnIt`.
//!
//! **Skip** (`skip`, and a triage `skip` decision, `claude`) on a `needs_human` item ([`ProjectLoop::skip_stopped`]) drops its
//! run, frees its lane, gives the lease back with a note (`report`, `release`) and then skips the item in the store
//! (`skip`), so no computer claims it again. Its branch and pull request are kept.
use super::parking::Claimed;
use super::{Abandon, Launch, Links, ProjectLoop, SessionStarter, Shared, attached};
use crate::item_lifecycle::{ItemState, PlaytestOutcome};
use crate::lane_pool::{Holder, LanePool, Want};
use crate::orchestrator::steps::state_name;
use crate::telemetry::{Event, event};
use crate::text::is_blank;
use crate::triage::schedule::nothing_to_continue;
use crate::view::ItemCommand;

/// A Continue waiting for a lane: the item and the notes (picture paths included) to send.
pub(super) type PendingContinue = (String, Option<String>);

impl ProjectLoop {
    /// Takes in this project's queued commands, then carries on every Continue that can start. `room` is how
    /// many more sessions may run on the computer.
    pub(super) async fn carry_out_commands(
        &mut self,
        pool: &mut LanePool,
        starter: &dyn SessionStarter,
        mut room: u32,
        shared: &mut Shared<'_>,
    ) {
        for command in shared.links.item_commands.take(&self.id) {
            if let ItemCommand::Continue { item, .. }
            | ItemCommand::StartOver { item, .. }
            | ItemCommand::Skip { item, .. } = &command
            {
                self.drop_claudes(item);
            }
            let (name, item, notes, start_over) = match command {
                ItemCommand::Continue {
                    item, notes, attached, ..
                } => (
                    "continue",
                    item,
                    attached::notes_with_pictures((&self.client, self.repo), &self.id, shared.links, notes, attached)
                        .await,
                    false,
                ),
                ItemCommand::StartOver {
                    item, notes, attached, ..
                } => (
                    "start over",
                    item,
                    attached::notes_with_pictures((&self.client, self.repo), &self.id, shared.links, notes, attached)
                        .await,
                    true,
                ),
                ItemCommand::Skip { item, .. } => {
                    self.skip_stopped(pool, &item, false, shared).await;
                    continue;
                }
                ItemCommand::Playtest {
                    id,
                    passed,
                    notes,
                    attached,
                    ..
                } => {
                    let Some(notes) = attached::notes_with_pictures(
                        (&self.client, self.repo),
                        &self.id,
                        shared.links,
                        notes,
                        attached,
                    )
                    .await
                    else {
                        continue;
                    };
                    if self.runs.contains_key(&id) {
                        self.playtest_answer(&id, passed, notes.as_deref(), shared.links).await;
                    } else {
                        self.owe_answer(&id, passed, notes, shared.links).await;
                    }
                    continue;
                }
                ItemCommand::Answer {
                    item,
                    mut answers,
                    attached,
                    ..
                } => {
                    // The pictures' paths go after the last answer (`withPictures`).
                    let last = answers.pop();
                    let Some(last) = attached::notes_with_pictures(
                        (&self.client, self.repo),
                        &self.id,
                        shared.links,
                        last,
                        attached,
                    )
                    .await
                    else {
                        continue;
                    };
                    answers.extend(last);
                    self.take_answer(item, answers);
                    continue;
                }
                ItemCommand::Play { .. }
                | ItemCommand::Stop { .. }
                | ItemCommand::RestartPlay { .. }
                | ItemCommand::PlayItem { .. }
                | ItemCommand::StopItem { .. }
                | ItemCommand::RestartItem { .. } => continue,
            };
            let Some(notes) = notes else { continue };
            self.queue_send_back(item, notes, start_over, name);
        }
        if shared.stopping {
            return;
        }
        for (item, notes) in std::mem::take(&mut self.continuing) {
            if !self
                .continue_item(pool, &item, &notes, &mut room, starter, shared)
                .await
            {
                self.continuing.push((item, notes));
            }
        }
        for (item, notes) in std::mem::take(&mut self.starting_over) {
            if !self
                .start_over(&item, (notes.as_deref(), false), (pool, starter), (&mut room, shared))
                .await
            {
                self.starting_over.push((item, notes));
            }
        }
        self.release_playtests();
        for (item, message) in std::mem::take(&mut self.playtest_fails) {
            if !self
                .resume_after_playtest(
                    pool,
                    &item,
                    message.as_deref().unwrap_or_default(),
                    &mut room,
                    starter,
                    shared,
                )
                .await
            {
                self.playtest_fails.push((item, message));
            }
        }
        for (item, passed, notes) in std::mem::take(&mut self.playtest_pending) {
            self.playtest_answer(&item, passed, notes.as_deref(), shared.links)
                .await;
        }
        self.carry_on_unasked();
        self.carry_out_answers(pool, starter, &mut room, shared).await;
        self.start_lane_resumes(pool, &mut room, starter, shared).await;
        let waiting: Vec<&String> = self
            .continuing
            .iter()
            .chain(&self.starting_over)
            .map(|(id, _)| id)
            .collect();
        self.claude_pending.retain(|id| waiting.contains(&id));
    }

    /// Queues a Continue or Start over for an item stopped here (`needs_human`), dropping and logging it for any other, or one
    /// already waiting for a lane. `name` is the command's, for the log.
    pub(super) fn queue_send_back(&mut self, item: String, notes: Option<String>, start_over: bool, name: &str) {
        let stopped = self.runs.get(&item).is_some_and(|r| r.state == ItemState::NeedsHuman);
        let waiting = (self.continuing.iter())
            .chain(&self.starting_over)
            .any(|(id, _)| *id == item);
        if !stopped || waiting {
            tracing::info!("{}: dropped a {name} for {item}: it isn't stopped here", self.id);
            return;
        }
        let queue = if start_over {
            &mut self.starting_over
        } else {
            &mut self.continuing
        };
        queue.push((item, notes.filter(|n| !is_blank(n))));
    }

    /// With `playtests` off, lets every `awaiting_playtest` run go on to its merge as if passed, and forgets any
    /// failure or owed answer held for it. Nothing is left waiting, so a second pass does nothing.
    fn release_playtests(&mut self) {
        if self.project.playtests != crate::config::Playtests::Off {
            return;
        }
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, r)| r.state == ItemState::AwaitingPlaytest)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.playtest_fails.retain(|(item, _)| *item != id);
            self.unanswered.remove(&id);
            let run = self.runs.get_mut(&id).expect("listed above");
            run.playtest_finished(PlaytestOutcome::Passed, &self.project);
            let to = state_name(run.state);
            self.events.add_in(
                &self.id,
                Event::ItemState(event::ItemState {
                    item: Some(id),
                    from: Some("awaiting_playtest".into()),
                    to: Some(to.into()),
                    note: Some("playtests are off: released".into()),
                    ..Default::default()
                }),
            );
        }
    }

    /// Takes in a person's answer to the playtest of `item_id`. Only an `awaiting_playtest` item takes it; any
    /// other, or an unknown one, has the command dropped and logged. A pass moves the item on at once; a fail past
    /// `max_review_rounds` stops it (`needs_human`); any other fail waits for a lane to resume the implementer.
    pub(super) async fn playtest_answer(&mut self, item_id: &str, passed: bool, notes: Option<&str>, links: &Links) {
        let Some(review_rounds) = self
            .runs
            .get(item_id)
            .filter(|r| r.state == ItemState::AwaitingPlaytest)
            .map(|r| r.review_rounds)
        else {
            tracing::info!(
                "{}: dropped a playtest answer for {item_id}: it isn't awaiting a playtest here",
                self.id
            );
            return;
        };
        if self.playtest_fails.iter().any(|(id, _)| id == item_id) {
            tracing::info!(
                "{}: dropped a playtest answer for {item_id}: one is already waiting",
                self.id
            );
            return;
        }
        let note = |who: &str| Some(format!("a person's playtest: {who}"));
        let (outcome, who) = if passed {
            (PlaytestOutcome::Passed, "passed")
        } else {
            (PlaytestOutcome::Failed, "found a problem")
        };
        if !passed && review_rounds < self.project.max_review_rounds {
            let notes = notes.and_then(crate::text::non_blank);
            let mut message = match notes {
                Some(n) => format!("A person played this build and found a problem. Their notes:\n\n{n}"),
                None => "A person played this build and found a problem, but left no notes.".to_string(),
            };
            // What they were asked to check, when this item's review kept it (TypeScript `playtestHere`).
            if let Some(asked) = self.records.get(item_id).and_then(|r| r.flow.playtest.as_ref()) {
                let steps: String = (asked.steps.iter().enumerate())
                    .map(|(i, s)| format!("\n{}. {s}", i + 1))
                    .collect();
                message.push_str(&format!("\n\nWhat they checked: {}{steps}", asked.what));
            }
            self.playtest_fails.push((item_id.to_string(), Some(message)));
            return;
        }
        // An item parked for its try-out is claimed back by name before its state is written here, the same as a
        // failure resumed past a lane wait (`resume_after_playtest`). Without this, a restart between the state
        // advance below and `claim_back`'s next pass loses it: `restore_parked` rebuilds the run from the state it
        // was parked in (still `awaiting_playtest`), which matches `parked`'s own unmoved entry, so `claim_back`
        // never sees a reason to reclaim it again.
        if self.parked.contains_key(item_id) && !self.leases.contains_key(item_id) {
            match self.claim_one(item_id, links).await {
                Claimed::Held => {}
                Claimed::Gone => return,
                Claimed::Later => {
                    self.playtest_pending
                        .push((item_id.to_string(), passed, notes.map(str::to_string)));
                    return;
                }
            }
        }
        let Some(run) = self.runs.get_mut(item_id) else {
            return;
        };
        run.playtest_finished(outcome, &self.project);
        let to = state_name(run.state);
        self.tryout_answered(item_id);
        self.events.add_in(
            &self.id,
            Event::ItemState(event::ItemState {
                item: Some(item_id.to_string()),
                from: Some("awaiting_playtest".into()),
                to: Some(to.into()),
                note: note(who),
                ..Default::default()
            }),
        );
    }

    /// Carries out one failed playtest: the implementer resumes on the item's existing branch with the message.
    /// False when it must wait for a lane or a session slot.
    async fn resume_after_playtest(
        &mut self,
        pool: &mut LanePool,
        item_id: &str,
        message: &str,
        room: &mut u32,
        starter: &dyn SessionStarter,
        shared: &mut Shared<'_>,
    ) -> bool {
        if !self
            .runs
            .get(item_id)
            .is_some_and(|r| r.state == ItemState::AwaitingPlaytest)
        {
            tracing::info!(
                "{}: dropped a playtest answer for {item_id}: it isn't awaiting a playtest here",
                self.id
            );
            return true;
        }
        if *room == 0 {
            return false;
        }
        // An item parked for its try-out is claimed back by name before anything is done for it; if another computer has it now
        // the answer has nowhere to go and is dropped.
        if self.parked.contains_key(item_id) && !self.leases.contains_key(item_id) {
            match self.claim_one(item_id, shared.links).await {
                Claimed::Held => {}
                Claimed::Gone => return true,
                Claimed::Later => return false,
            }
        }
        let lane_less = pool.lane_of(&self.id, item_id).is_none();
        let Some(lane) = self.take_lane(pool, item_id) else {
            return false;
        };
        if self.start_held(pool, shared, lane) {
            self.give_back_lane(pool, item_id, lane);
            return false;
        }
        let run = self.runs.get_mut(item_id).expect("checked above");
        run.playtest_finished(PlaytestOutcome::Failed, &self.project);
        let to = run.state;
        self.tryout_answered(item_id);
        self.events.add_in(
            &self.id,
            Event::ItemState(event::ItemState {
                item: Some(item_id.to_string()),
                from: Some("awaiting_playtest".into()),
                to: Some(state_name(to).into()),
                lane: Some(lane),
                note: Some("a person's playtest: found a problem".into()),
                ..Default::default()
            }),
        );
        // An item with no lane (it waited for the try-out with its change on the host) starts a new session on its pushed
        // branch, as a send-back from CI does (`lane_resumes.rs`).
        let message = if lane_less {
            let has_pr = self.records.get(item_id).is_some_and(|r| r.flow.pr_url.is_some());
            crate::orchestrator::fresh_start::picking_up_prompt(has_pr, &self.project.base_branch, message)
        } else {
            message.to_string()
        };
        let kind = Launch::Continuing(message);
        *room -= u32::from(self.launch(pool, item_id, lane, kind, starter, shared).await);
        true
    }

    /// The person's answer ended the try-out the review asked for: it is no longer asked of anyone, here or in the item's details.
    fn tryout_answered(&mut self, item_id: &str) {
        if let Some(record) = self.records.get_mut(item_id) {
            record.flow.playtest = None;
        }
        self.sync_tryouts(item_id);
    }

    /// A person acted on `item_id`, so Claude's decision waiting for a lane is dropped (06.9 bullet 17).
    pub(super) fn drop_claudes(&mut self, item_id: &str) {
        if self.claude_pending.remove(item_id) {
            self.continuing.retain(|(id, _)| id != item_id);
            self.starting_over.retain(|(id, _)| id != item_id);
        }
    }

    /// "Claude" or "a person": who chose what is being carried out for `item_id`.
    fn chooser(&self, item_id: &str) -> &'static str {
        if self.claude_pending.contains(item_id) {
            "Claude"
        } else {
            "a person"
        }
    }

    /// Skips a stopped item (`claude`: the triager's decision, else a person's button): the run is dropped (`item_state`, `needs_human` to `skipped`), the lane freed and the
    /// lease released with a note, and the skip is kept owed (`unskipped`) until the store has taken the release and
    /// the `skip`; `flush_owed` sends both again on later passes. An item that isn't stopped here has its command dropped and logged.
    pub(super) async fn skip_stopped(
        &mut self,
        pool: &mut LanePool,
        item_id: &str,
        claude: bool,
        shared: &mut Shared<'_>,
    ) {
        let (who, lower) = if claude {
            ("Claude", "Claude")
        } else {
            ("A person", "a person")
        };
        if !self.runs.get(item_id).is_some_and(|r| r.state == ItemState::NeedsHuman) {
            tracing::info!("{}: dropped a skip for {item_id}: it isn't stopped here", self.id);
            return;
        }
        self.runs.remove(item_id);
        self.items.remove(item_id);
        self.free_lane(pool, item_id, "skipped", &format!("{lower} chose Skip"));
        self.events.add_in(
            &self.id,
            Event::ItemState(event::ItemState {
                item: Some(item_id.to_string()),
                from: Some("needs_human".into()),
                to: Some("skipped".into()),
                note: Some(format!("{lower} chose Skip")),
                ..Default::default()
            }),
        );
        let Some(lease) = self.leases.remove(item_id) else {
            return;
        };
        self.list_unreleased(item_id.to_string(), lease, format!("{who} chose Skip."));
        self.unskipped.insert(item_id.to_string());
        self.save_leases();
        self.flush_owed(shared.links).await;
    }

    fn want(&self, item_id: &str) -> Want {
        Want {
            project: self.id.clone(),
            item: item_id.to_string(),
            chore: false,
            last_lane: self.last_lane.get(item_id).copied(),
            fix_queued: false,
        }
    }

    fn lane_taken(&mut self, item_id: &str, lane: u32) {
        self.events.add_in(
            &self.id,
            Event::LaneTaken(event::LaneTaken {
                item: Some(item_id.to_string()),
                lane: Some(lane),
                ..Default::default()
            }),
        );
    }

    /// Hands back a lane claimed for `item_id` that can't be used yet.
    pub(super) fn give_back_lane(&self, pool: &mut LanePool, item_id: &str, lane: u32) {
        pool.release(
            lane,
            &Holder::Item {
                project: self.id.clone(),
                item: item_id.to_string(),
            },
        );
    }

    /// Claims a lane for the item and records it.
    pub(super) fn take_lane(&mut self, pool: &mut LanePool, item_id: &str) -> Option<u32> {
        let lane = pool.claim(&self.want(item_id))?;
        self.lane_taken(item_id, lane);
        Some(lane)
    }

    /// Carries out one Continue. False when it must wait for a lane or a session slot.
    async fn continue_item(
        &mut self,
        pool: &mut LanePool,
        item_id: &str,
        notes: &Option<String>,
        room: &mut u32,
        starter: &dyn SessionStarter,
        shared: &mut Shared<'_>,
    ) -> bool {
        let Some(run) = self.runs.get(item_id).filter(|r| r.state == ItemState::NeedsHuman) else {
            tracing::info!("{}: dropped a continue for {item_id}: it isn't stopped here", self.id);
            return true;
        };
        let at_limit = run.slice >= self.project.max_slices_per_item + run.extra_slices;
        let record = self.records.get(item_id);
        let branch =
            (record.and_then(|r| r.branch.as_deref())).or(self.items.get(item_id).and_then(|i| i.branch.as_deref()));
        let pr_url = self.items.get(item_id).and_then(|i| i.pr_url.as_deref());
        let session = record.and_then(|r| r.impl_session_id.as_deref());
        if !at_limit && nothing_to_continue(branch, pr_url, session) {
            tracing::info!("{}: {item_id} has nothing to continue from; starting it over", self.id);
            return self
                .start_over(item_id, (notes.as_deref(), true), (pool, starter), (room, shared))
                .await;
        }
        let checks_only = notes.is_none() && !at_limit;
        if !checks_only && *room == 0 {
            return false;
        }
        let Some(lane) = self.take_lane(pool, item_id) else {
            return false;
        };
        if !checks_only && self.start_held(pool, shared, lane) {
            self.give_back_lane(pool, item_id, lane);
            return false;
        }
        let run = self.runs.get_mut(item_id).expect("checked above");
        if at_limit {
            run.resume_past_slice_limit(&self.project);
        } else {
            run.resume_from_needs_human();
            if checks_only {
                run.state = ItemState::Checking;
            }
        }
        let to = run.state;
        let who = self.chooser(item_id);
        self.events.add_in(
            &self.id,
            Event::ItemState(event::ItemState {
                item: Some(item_id.to_string()),
                from: Some("needs_human".into()),
                to: Some(state_name(to).into()),
                lane: Some(lane),
                note: Some(format!("{who} chose Continue")),
                ..Default::default()
            }),
        );
        if to == ItemState::Implementing {
            let kind = match notes {
                Some(text) => Launch::Continuing(text.clone()),
                None => Launch::Fresh,
            };
            *room -= u32::from(self.launch(pool, item_id, lane, kind, starter, shared).await);
        } else {
            self.remember(item_id, Some(lane), None, None);
            self.save_leases();
        }
        true
    }

    /// Carries out one Start over (`redirected`: it's a Continue with nothing to continue from, so the note says so).
    /// False when it must wait for a lane or a session slot.
    async fn start_over(
        &mut self,
        item_id: &str,
        (notes, redirected): (Option<&str>, bool),
        (pool, starter): (&mut LanePool, &dyn SessionStarter),
        (room, shared): (&mut u32, &mut Shared<'_>),
    ) -> bool {
        if !self.runs.get(item_id).is_some_and(|r| r.state == ItemState::NeedsHuman) {
            tracing::info!("{}: dropped a start over for {item_id}: it isn't stopped here", self.id);
            return true;
        }
        if *room == 0 || self.decisions_of(item_id).is_none() {
            return false;
        }
        let Some(lane) = pool.claim(&self.want(item_id)) else {
            return false;
        };
        if self.start_held(pool, shared, lane) {
            self.give_back_lane(pool, item_id, lane);
            return false;
        }
        let item = self.items.get(item_id);
        let old = Abandon {
            project: self.id.clone(),
            branch: self
                .records
                .get(item_id)
                .and_then(|r| r.branch.clone())
                .or(item.and_then(|i| i.branch.clone())),
            pr_url: item.and_then(|i| i.pr_url.clone()),
        };
        if let Err(why) = starter.abandon(old).await {
            tracing::warn!("{}: didn't start {item_id} over: {why}", self.id);
            let holder = Holder::Item {
                project: self.id.clone(),
                item: item_id.to_string(),
            };
            pool.release(lane, &holder);
            return true;
        }
        self.lane_taken(item_id, lane);
        let who = self.chooser(item_id);
        let attempt = self.attempt_of(item_id) + 1;
        let slice = self.runs.get(item_id).map_or(0, |r| r.slice);
        if let Some(record) = self.records.get_mut(item_id) {
            record.slice = slice;
        }
        if let Some(held) = self.decisions.get_mut(item_id) {
            held.now.attempt = Some(attempt + 1);
        }
        let run = self.runs.get_mut(item_id).expect("checked above");
        run.resume_from_needs_human();
        self.events.add_in(
            &self.id,
            Event::ItemState(event::ItemState {
                item: Some(item_id.to_string()),
                from: Some("needs_human".into()),
                to: Some("implementing".into()),
                lane: Some(lane),
                note: Some(if !redirected {
                    format!("{who} chose Start over")
                } else if who == "Claude" {
                    "Started over by Claude: there was nothing to continue from".into()
                } else {
                    "Started over: there was nothing to continue from".into()
                }),
                ..Default::default()
            }),
        );
        self.remember(item_id, Some(lane), None, None);
        *room -= u32::from(
            self.launch(
                pool,
                item_id,
                lane,
                Launch::StartOver(notes.map(str::to_string)),
                starter,
                shared,
            )
            .await,
        );
        true
    }
}
