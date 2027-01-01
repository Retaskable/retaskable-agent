//! A session that is a Direct Drive ticket (Retaskable.com's docs/specs/direct-drive.md; docs/specs/direct-drive.md here):
//! its turns are runs of the ticket's piece. A turn that ends with changes and nothing to ask goes on by itself: the
//! project's checks, the session's own review (`prompts/drive-review.md`), then the change opened, which any computer
//! watches and merges. Failed checks and what the review finds go back to the same session, at most [`ROUNDS`] times. It
//! stops for a question, or when it's stuck. Checks that fail on the open change come back here as a fix that is due.
//!
//! Every end of a run is kept until the store has taken it (`owed`), so a store that can't be reached loses nothing.
use super::*;
use crate::backlog::BacklogError;
use crate::backlog::drive::{DirectDrive, DriveRun, DriveStart, Due};
use crate::backlog::runs::RunDoneError;
use crate::expert::{Mode, Verdict};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How often the session may be sent back to fix its change (checks or its own review) before it waits for its person.
const ROUNDS: u32 = 3;
/// The least between two tries at telling the store a run ended.
const OWED_EVERY: Duration = Duration::from_secs(5);
/// The waits before opening a change is tried again: the code host may only be out of reach for a moment.
const REOPEN: [Duration; 4] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
];
/// How often the open changes are read, for a step that is due.
const READ_EVERY: Duration = Duration::from_secs(10);
/// How often the project's tickets are listed again, for one moved to this computer (section 6b).
pub(super) const REREAD: Duration = Duration::from_secs(30);
/// The most of a piece's timeline note, and of what a stuck or asking session says, the store takes.
const NOTE_MAX: usize = 500;
const WHAT_MAX: usize = 4000;

/// A session's lane as it is once a turn ended: committed, with the project's checks run on what changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ready {
    pub head: String,
    /// Whether there is anything to send on: commits the base doesn't have, and a head other than the last one opened.
    pub changed: bool,
    pub stat: String,
    pub diff: String,
    pub checks: String,
    /// What to tell the session when a blocking check failed.
    pub failures: Option<String>,
}

pub struct ReadyJob {
    pub project: ProjectConfig,
    pub lane: u32,
    /// The head the change was last opened at, when this agent knows it.
    pub since: Option<String>,
}

enum Step {
    Ready(JoinHandle<Result<Ready, String>>),
    Open(JoinHandle<Result<Opened, String>>),
}

#[derive(Default)]
pub(super) struct Drive {
    /// The run the session holds, from a turn's start until its end is told.
    token: Option<String>,
    /// The turn running (or just ended) is the session's review of its change.
    reviewing: bool,
    rounds: u32,
    step: Option<Step>,
    /// Opening the change failed: when it is tried again, and how often it has been.
    reopen: Option<Instant>,
    reopened: usize,
    /// What the turn was told, and whether it is already the second try at it.
    pub(super) told: String,
    again: bool,
    /// The checks' result the review is on.
    ready: Option<Ready>,
    /// The person asked for the open change to go on as it is.
    send_on: bool,
    /// A change is open, so a fix may come due; and the head it was opened at.
    sent: bool,
    sent_head: Option<String>,
    /// The run is a fix nobody asked for in words: ending it with no change is being stuck.
    due: bool,
    /// What a fix was to put right, told with the person's message.
    also: Option<String>,
    /// The last turn ended at the usage limit: it goes on by itself once that lifts.
    carry_on: bool,
    owed: Option<(String, Value)>,
    owed_at: Option<Instant>,
    /// What its open change waits for, as the store last said.
    pub(super) out: Option<Due>,
    asked_due: Option<Instant>,
    /// What the cut-off turn was about, when a restart cut it.
    was: Option<String>,
    /// When the store last refused a turn for the person's message, which stays queued.
    refused: Option<Instant>,
    /// The last queued message the person was told waits: each one they send meanwhile is told once.
    waits_told: Option<String>,
    /// In the source root: the person was told this waits for another session's turn there.
    turn_told: bool,
    over: Option<Over>,
}

impl Drive {
    pub(super) fn held(token: String) -> Self {
        Self {
            token: Some(token),
            ..Self::default()
        }
    }

    /// A ticket had again after a restart: its change may be open.
    fn again(was: Option<String>, sent_head: Option<String>) -> Self {
        Self {
            sent: true,
            sent_head,
            carry_on: was.is_some(),
            was,
            ..Self::default()
        }
    }

    pub(super) fn token(&self) -> Option<&String> {
        self.token.as_ref()
    }

    /// The turn ended at the usage limit: it goes on by itself once that lifts.
    pub(super) fn cut(&mut self) {
        self.carry_on = self.token.is_some();
    }

    pub(super) fn carries_on(&self) -> bool {
        self.carry_on
    }

    pub(super) fn mode(&self) -> Mode {
        if self.reviewing { Mode::Review } else { Mode::Drive }
    }

    /// Between a turn and the next: checks running, the change being opened, or an end the store hasn't taken.
    fn busy(&self) -> bool {
        self.step.is_some() || self.owed.is_some() || self.reopen.is_some()
    }

    /// The store ended the run: what is still going on for it is thrown away.
    pub(super) fn lose(&mut self) {
        self.token = None;
        self.owed = None;
        self.reviewing = false;
        self.reopen = None;
        self.abort();
    }

    pub(super) fn opening(&self) -> bool {
        matches!(self.step, Some(Step::Open(_)))
    }

    pub(super) fn abort(&mut self) {
        match self.step.take() {
            Some(Step::Ready(t)) => t.abort(),
            Some(Step::Open(t)) => t.abort(),
            None => {}
        }
    }
}

/// What a ticket's session keeps on disk for a restart, which drops the session: what the person asked for first, and what
/// the turn it is in is about (`None` between turns), so a turn that is cut off goes on.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Kept {
    request: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    doing: Option<String>,
    /// That turn is a fix nobody asked for in words.
    #[serde(default)]
    due: bool,
    /// The person pressed Stop and hasn't written since.
    #[serde(default)]
    stopped: bool,
    /// The question it waits on, with the answers to pick from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ask: Option<expert::Question>,
    /// A child in the owner's care drives it: their age, for when the store's copy is late or missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    viewer_age: Option<u8>,
}

fn kept_at(cx: &Cx<'_>, id: &str) -> Option<PathBuf> {
    Some(cx.kept.as_ref()?.join(format!("{id}.json")))
}

pub(super) fn keep(cx: &Cx<'_>, id: &str, s: &Session, doing: Option<&str>) {
    let Some(path) = kept_at(cx, id) else { return };
    let kept = Kept {
        request: s.request.clone(),
        doing: doing.map(String::from),
        due: s.drive.as_ref().is_some_and(|d| d.due),
        stopped: s.stopped,
        ask: s.ask.clone(),
        viewer_age: s.viewer_age,
    };
    let wrote = (path.parent().map_or(Ok(()), std::fs::create_dir_all))
        .and_then(|()| std::fs::write(&path, serde_json::to_vec(&kept).unwrap_or_default()));
    if let Err(e) = wrote {
        tracing::warn!("{}: Direct Drive {id}: what it is doing couldn't be kept: {e}", cx.id);
    }
}

pub(super) fn forget(cx: &Cx<'_>, id: &str) {
    if let Some(path) = kept_at(cx, id) {
        let _ = std::fs::remove_file(path);
    }
}

/// The session's part in the ticket is over, by what the store refused a turn with or says of the ticket: it is finished,
/// its person handed it to every computer, or moved it to another of theirs (section 6b).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over {
    Finished,
    Released,
    Moved,
}

fn over(e: &BacklogError) -> Option<Over> {
    let said = e.to_string();
    if e.code() == Some("not_found") || said.contains("is finished") {
        Some(Over::Finished)
    } else if said.contains("isn't a Direct Drive ticket") {
        Some(Over::Released)
    } else if said.contains("is driven on") {
        Some(Over::Moved)
    } else {
        None
    }
}

/// Whether a ticket the store listed is over for this computer. A row naming no computer (an older store's) can't say it
/// moved.
fn over_of(f: &crate::backlog::drive::SavedDrive, machine: &str) -> Option<Over> {
    if f.item.status != crate::backlog::ItemStatus::Building {
        return Some(Over::Finished);
    }
    match &f.direct_drive {
        None => Some(Over::Released),
        Some(d) if !d.machine.is_empty() && d.machine != machine => Some(Over::Moved),
        Some(_) => None,
    }
}

/// How a turn ended, as far as the ticket goes.
pub(super) enum Ended {
    Done(Reply),
    Stopped,
    Failed(String),
    Limited,
}

impl Ended {
    pub(super) fn of(end: &TurnEnd) -> Self {
        match end {
            TurnEnd::Done { reply, .. } => Self::Done(reply.clone()),
            TurnEnd::Stopped => Self::Stopped,
            TurnEnd::Failed(why) => Self::Failed(why.clone()),
            TurnEnd::Limited(_) => Self::Limited,
        }
    }
}

/// A new ticket and its session: in Building at once, on a lane of its own, its first message queued. `viewer_age`: a
/// child in the owner's care drives it (section 8).
#[allow(clippy::too_many_arguments)]
pub(super) async fn start(
    cx: &Cx<'_>,
    ex: &mut Experts,
    pool: &mut LanePool,
    by: &str,
    request: &str,
    (engine, model): (EngineId, Option<String>),
    source_root: bool,
    viewer_age: Option<u8>,
) -> Result<Value, String> {
    if cx.no_experts {
        return Err("This computer takes no Direct Drive sessions: start it on another one.".into());
    }
    if !cx.drives {
        return Err("This computer is still starting: try again in a moment.".into());
    }
    // Cursor writes what it may do into the folder it runs in, over the person's own `.cursor/cli.json`.
    if source_root && engine == EngineId::Cursor {
        return Err("Cursor can't run in your source folder: pick another engine.".into());
    }
    let title = expert::title(request);
    let on = engine.to_string();
    let mut added = None;
    for n in 1..=expert::ID_TRIES {
        let id = expert::drive_id_for(&title, n);
        if ex.sessions.contains_key(&id) {
            continue;
        }
        let ticket = DriveStart {
            id: &id,
            title: &title,
            request,
            started_by: by,
            engine: &on,
            model: model.as_deref(),
            source_root,
            viewer_age,
        };
        match (cx.client.drive_start(cx.repo, Some(cx.token), &ticket, &cx.agent)).await {
            Ok(run) => {
                added = Some((id, run));
                break;
            }
            Err(e) if e.is_conflict() => {}
            Err(e) => return Err(format!("The backlog store refused the new session: {e}")),
        }
    }
    let (id, run) = added.ok_or("Couldn't find a free id for the session.")?;
    let first = match cx.queue.add(&id, request, by, &[], false).await {
        Ok(first) => first,
        Err(e) => {
            let _ = cx.client.skip(cx.repo, Some(cx.token), &id).await;
            return Err(format!("{e}"));
        }
    };
    let item = crate::backlog::Item {
        id: id.clone(),
        title: title.clone(),
        ..Default::default()
    };
    let mut s = Session::new(by.to_string(), &id, &title, String::new(), item, request.to_string());
    s.viewer_age = viewer_age;
    if source_root {
        in_source_root(&mut s);
    }
    s.place(cx.holder(&id), pool);
    s.queue = vec![first];
    s.engine = engine;
    s.model = model;
    s.detail = Detail::Working;
    s.drive = Some(Drive::held(run.token));
    keep(cx, &id, &s, Some(request));
    ex.sessions.insert(id.clone(), s);
    Ok(json!({ "itemId": id }))
}

/// The session runs in the project's source root: no lane, and no branch of its own.
fn in_source_root(s: &mut Session) {
    s.source_root = true;
    s.branch = String::new();
}

/// Has the tickets again that a restart dropped, at the project's first pass (theirs may be a fix that is due), and
/// every [`REREAD`] after takes in one moved to this computer and learns of one moved away (section 6b).
pub(super) async fn restore(cx: &Cx<'_>, ex: &mut Experts) {
    if !cx.drives || !ex.reread_due() {
        return;
    }
    let saved = match cx.client.drive_saved(cx.repo, Some(cx.token), None).await {
        Ok(saved) => saved,
        Err(e) => {
            tracing::warn!("{}: couldn't read the Direct Drive tickets: {e}", cx.id);
            return;
        }
    };
    ex.restored_at = Some(Instant::now());
    for found in saved {
        if let Some(s) = ex.sessions.get_mut(&found.item.id) {
            // One had here, between turns: the store may say its part is over.
            if let Some(d) = s.drive.as_mut().filter(|d| d.token.is_none() && d.over.is_none()) {
                d.over = over_of(&found, &cx.agent.machine);
            }
            continue;
        }
        if ex.owed.contains_key(&found.item.id) {
            continue;
        }
        let head = found.sent_head();
        let open = found.item.status == crate::backlog::ItemStatus::Building;
        if let Some(d) = found.direct_drive.filter(|d| open && d.machine == cx.agent.machine) {
            take_in(cx, ex, found.item, d, head);
        }
    }
}

/// A saved ticket as a session with no lane, on the branch its work is on and the engine it started on.
pub(super) fn take_in(
    cx: &Cx<'_>,
    ex: &mut Experts,
    item: crate::backlog::Item,
    saved: DirectDrive,
    head: Option<String>,
) {
    let id = item.id.clone();
    if ex.sessions.contains_key(&id) || !expert::is_session_id(&id) {
        return;
    }
    let title = item.title.clone();
    let kept: Kept = (kept_at(cx, &id).and_then(|p| std::fs::read(p).ok()))
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| Kept {
            request: title.clone(),
            ..Kept::default()
        });
    let mut s = Session::new(saved.started_by.clone(), &id, &title, String::new(), item, kept.request);
    s.viewer_age = saved.viewer_age.or(kept.viewer_age);
    // The ticket's own engine and model first (picked at its start or by a move); what a transcript here says otherwise.
    let own = (saved.engine.as_deref().and_then(crate::config::parse_engine))
        .map(|e| (crate::engines::choose::program_of(e), saved.model.clone()));
    if let Some((engine, model)) = own.or_else(|| cx.host.started_on(cx.project, &id)) {
        s.engine = engine;
        s.model = model;
    }
    let source_root = saved.in_source_root();
    s.from_branch = !source_root;
    s.picked_up = true;
    s.drive = Some(Drive {
        due: kept.due,
        ..Drive::again(kept.doing, head)
    });
    if source_root {
        in_source_root(&mut s);
        if let Some(d) = &mut s.drive {
            // It never opens a change.
            (d.sent, d.sent_head) = (false, None);
        }
    }
    s.stopped = kept.stopped;
    if kept.ask.is_some() {
        s.detail = Detail::Asking;
        s.ask = kept.ask;
    }
    tracing::info!("{}: Direct Drive {id}: had again", cx.id);
    ex.sessions.insert(id, s);
}

/// Whether the session's next queued message may start a turn now, its run taken. With nothing queued, a fix that is due
/// (or a turn the usage limit cut) starts here instead. With `wait` another session's turn runs in the source root, so this
/// one's begins after it.
pub(super) async fn may_start(cx: &Cx<'_>, id: &str, s: &mut Session, pool: &mut LanePool, wait: bool) -> bool {
    let held_back = s.stopped || limit::held(s);
    let Some(d) = &mut s.drive else { return true };
    if d.busy() || d.over.is_some() || !cx.drives || crate::runs::winding_down() {
        return false;
    }
    if held_back {
        // Stopped between a turn and the next: the run doesn't outlast it.
        if d.token.is_some() {
            end(cx, id, s, "interrupted", json!({})).await;
        }
        return false;
    }
    if s.queue.is_empty() {
        // The message that was to go next was cancelled: the run goes on without it.
        if d.token.is_some() {
            go_further(cx, id, s).await;
            return false;
        }
        if !wait {
            go_on(cx, id, s, pool).await;
        }
        return false;
    }
    if wait {
        let told = std::mem::replace(&mut d.turn_told, true);
        s.detail = Detail::Idle;
        if !told {
            cx.note(
                id,
                &s.lease,
                "Waiting for another session's turn in the source folder to end",
            )
            .await;
        }
        return false;
    }
    d.turn_told = false;
    if d.refused.is_some_and(|t| t.elapsed() < cx.beat_every) {
        return false;
    }
    d.reviewing = false;
    d.due = false;
    d.rounds = 0;
    d.again = false;
    let asked = s.queue[0].text.clone();
    if d.token.is_some() {
        keep(cx, id, s, Some(&asked));
        return true;
    }
    match cx.client.drive_take(cx.repo, Some(cx.token), id, true, &cx.agent).await {
        Ok(run) => {
            d.also = run.what();
            d.token = Some(run.token);
            d.carry_on = false;
            d.refused = None;
            d.waits_told = None;
            keep(cx, id, s, Some(&asked));
            true
        }
        Err(e) => {
            // Merging, paused, or out of reach: the message waits, and the person is told once for each they send.
            d.refused = Some(Instant::now());
            let latest = s.queue.last().map(|q| q.id.clone());
            let new = latest.is_some() && d.waits_told != latest;
            d.waits_told = latest;
            d.over = over(&e);
            match d.over {
                Some(_) => cx.note(id, &s.lease, &format!("Your message wasn't sent: {e}")).await,
                None if new && e.is_conflict() => {
                    cx.note(id, &s.lease, &format!("Your message waits: {e}")).await;
                }
                None if new => tracing::warn!("{}: Direct Drive {id}: the turn couldn't be taken: {e}", cx.id),
                None => tracing::debug!("{}: Direct Drive {id}: the turn still couldn't be taken: {e}", cx.id),
            }
            false
        }
    }
}

/// With nothing said: a turn that was cut goes on, or a fix the open change needs is taken.
async fn go_on(cx: &Cx<'_>, id: &str, s: &mut Session, pool: &mut LanePool) {
    let Some(d) = &mut s.drive else { return };
    let carry_on = d.carry_on;
    // A refused try to carry on waits; a fix is only asked for when the store said one is due.
    let lately = carry_on && d.asked_due.is_some_and(|t| t.elapsed() < cx.beat_every);
    if d.token.is_some() || lately || !(carry_on || d.out == Some(Due::Fix)) {
        return;
    }
    d.asked_due = Some(Instant::now());
    d.out = None;
    let run: DriveRun = match cx
        .client
        .drive_take(cx.repo, Some(cx.token), id, carry_on, &cx.agent)
        .await
    {
        Ok(run) => run,
        // Nothing is due, which is nearly always the answer; or the ticket is over for this computer.
        Err(e) if e.is_conflict() || matches!(e.code(), Some("not_found" | "forbidden")) => {
            d.over = over(&e);
            return;
        }
        Err(e) => {
            tracing::warn!("{}: Direct Drive {id}: couldn't ask for a fix that is due: {e}", cx.id);
            return;
        }
    };
    let what = run.what();
    d.token = Some(run.token);
    d.carry_on = false;
    d.reviewing = false;
    d.rounds = 0;
    d.again = false;
    // A fix that was cut off is still one.
    d.due |= !carry_on;
    // What is kept for the next restart is what the turn is about, not that it was cut off.
    let about = d.was.take();
    let text = match (carry_on, what) {
        (true, _) => match &about {
            Some(was) => format!("Your last turn was cut off. Carry on from where it was. It was about:\n\n{was}"),
            None => "Your last turn was cut off by the usage limit. Carry on from where you were.".to_string(),
        },
        (false, Some(what)) => format!(
            "Your change is open, and it can't merge as it is. Put this right, on the same branch:\n\n{what}\n\nWhen it \
             conflicts with the base branch, merge `origin/{}` into your branch rather than rebase.",
            cx.project.base_branch
        ),
        (false, None) => "Your change needs another look before it can merge: check it and its CI.".to_string(),
    };
    cx.note(id, &s.lease, if carry_on { "Carrying on" } else { "Fixing its change" })
        .await;
    let text = if s.picked_up && s.session_id.is_none() {
        pick_up::first_message(s, &text)
    } else {
        text
    };
    keep(cx, id, s, Some(about.as_deref().unwrap_or(&text)));
    turn(cx, id, s, pool, text);
}

/// A turn nobody typed, where the session is placed (taking a lane again after a park).
fn turn(cx: &Cx<'_>, id: &str, s: &mut Session, pool: &mut LanePool, text: String) {
    s.place(cx.holder(id), pool);
    begin_turn(cx, id, s, text, Pictures::default(), None);
}

/// `message` with what the open change still had to put right, when the person wrote before that fix began.
pub(super) fn with_also(s: &mut Session, message: String) -> String {
    match s.drive.as_mut().and_then(|d| d.also.take()) {
        Some(what) => format!("{message}\n\nYour open change also still needs this put right:\n\n{what}"),
        None => message,
    }
}

/// Stop on a ticket whose change is out: it is taken back from its checks or the merge queue, so nothing merges until the
/// person writes again. Refused in words when it is too late.
pub(super) async fn stop_change(cx: &Cx<'_>, id: &str, s: &mut Session) -> Result<(), String> {
    let Some(d) = &mut s.drive else { return Ok(()) };
    if d.token.is_some() || !d.sent || s.stopped {
        return Ok(());
    }
    match cx.client.drive_take(cx.repo, Some(cx.token), id, true, &cx.agent).await {
        Ok(run) => {
            // What it was to put right is told with the next message.
            d.also = run.what();
            d.token = Some(run.token);
            d.out = None;
        }
        Err(e) if e.is_conflict() => return Err(format!("Too late to stop it: {e}")),
        Err(e) => return Err(format!("Couldn't stop it: {e}")),
    }
    end(cx, id, s, "interrupted", json!({})).await;
    cx.note(id, &s.lease, "Stopped: its open change waits for your next message")
        .await;
    Ok(())
}

/// A turn is over: what the ticket does next.
pub(super) async fn finished(cx: &Cx<'_>, id: &str, s: &mut Session, ended: Ended) {
    let Some(d) = &mut s.drive else { return };
    if d.token.is_none() {
        d.reviewing = false;
        return;
    }
    let reviewed = std::mem::take(&mut d.reviewing);
    match ended {
        Ended::Stopped | Ended::Limited => end(cx, id, s, "interrupted", json!({})).await,
        // Why is in the history already, as for any turn that failed.
        // The agent is stopping and took the engine with it: the next start carries the turn on.
        Ended::Failed(_) if crate::runs::winding_down() => {}
        // An engine that broke off (it quit, or asked for a permission nobody is there to give) gets one more try.
        Ended::Failed(why) if !s.stopped && s.queue.is_empty() && !std::mem::replace(&mut d.again, true) => {
            let told = std::mem::take(&mut d.told);
            cx.note(id, &s.lease, "Trying once more").await;
            if reviewed {
                return review(cx, id, s).await;
            }
            if !s.placed() {
                return;
            }
            let text = format!(
                "Your last turn broke off before you answered: {why}\n\nWork without whatever stopped it, and finish. The \
                 turn was about:\n\n{told}"
            );
            begin_turn(cx, id, s, text, Pictures::default(), None);
        }
        Ended::Failed(why) => wait_for_person(cx, id, s, &format!("The turn failed: {why}")).await,
        Ended::Done(reply) => {
            d.again = false;
            d.send_on = reply.send_on && !reviewed;
            if s.stopped {
                return end(cx, id, s, "interrupted", json!({})).await;
            }
            if let Some(why) = reply.stuck {
                return stuck(cx, id, s, &why).await;
            }
            if let Some(q) = reply.ask {
                let what = crate::text::truncate_utf16(&q.question, WHAT_MAX);
                return end(cx, id, s, "questions", json!({ "what": what })).await;
            }
            // The person wrote meanwhile: their message is the next turn, on the same run.
            if !s.queue.is_empty() {
                return;
            }
            if !reviewed {
                return go_further(cx, id, s).await;
            }
            match reply.verdict {
                Some(Verdict::Approve) => open(cx, s),
                Some(Verdict::Fix(problems)) => {
                    send_back(
                        cx,
                        id,
                        s,
                        &format!("Your review found this to put right:\n\n{problems}"),
                    )
                    .await;
                }
                None => {
                    stuck(
                        cx,
                        id,
                        s,
                        &format!("Its review of the change didn't approve it: {}", reply.summary),
                    )
                    .await
                }
            }
        }
    }
}

/// What follows a turn with nothing to ask: its change is checked. In the source root nothing does: what it changed is the
/// person's to commit, and the ticket waits for their next message.
async fn go_further(cx: &Cx<'_>, id: &str, s: &mut Session) {
    if s.source_root {
        s.detail = Detail::Idle;
        return end(cx, id, s, "rested", json!({})).await;
    }
    check(cx, s);
}

/// Commits what the turn left and runs the project's checks, off the loop.
fn check(cx: &Cx<'_>, s: &mut Session) {
    let (Some(d), Some(lane)) = (&mut s.drive, s.lane) else {
        return;
    };
    let job = ReadyJob {
        project: cx.project.clone(),
        lane,
        since: d.sent_head.clone(),
    };
    d.step = Some(Step::Ready(tokio::spawn(cx.host.ready(job))));
    s.detail = Detail::Working;
}

/// Pushes the branch and opens its change (or finds the open one), off the loop.
fn open(cx: &Cx<'_>, s: &mut Session) {
    let body = format!(
        "{}\n\nDriven by {} with Retaskable's Direct Drive.",
        crate::text::truncate(s.request.trim(), 4000),
        s.started_by
    );
    let (Some(d), Some(lane)) = (&mut s.drive, s.lane) else {
        return;
    };
    let job = ShipJob {
        project: cx.project.clone(),
        lane,
        branch: s.branch.clone(),
        target: s.branch.clone(),
        prepare: false,
        title: s.title.clone(),
        body,
    };
    d.step = Some(Step::Open(tokio::spawn(cx.host.ship(job))));
    s.detail = Detail::Working;
}

/// Sends the session back to its change with `text`, unless it has been already [`ROUNDS`] times.
async fn send_back(cx: &Cx<'_>, id: &str, s: &mut Session, text: &str) {
    let Some(d) = &mut s.drive else { return };
    d.rounds += 1;
    if d.rounds > ROUNDS {
        return stuck(cx, id, s, &format!("Still not right after {ROUNDS} rounds. {text}")).await;
    }
    if s.lane.is_none() {
        return;
    }
    begin_turn(cx, id, s, text.to_string(), Pictures::default(), None);
}

async fn stuck(cx: &Cx<'_>, id: &str, s: &mut Session, why: &str) {
    cx.note(id, &s.lease, &format!("Stuck: {why}")).await;
    wait_for_person(cx, id, s, why).await;
}

async fn wait_for_person(cx: &Cx<'_>, id: &str, s: &mut Session, why: &str) {
    s.detail = Detail::Asking;
    end(
        cx,
        id,
        s,
        "stuck",
        json!({ "what": crate::text::truncate_utf16(why, WHAT_MAX) }),
    )
    .await;
}

/// The run ended `outcome`: told now, and again until the store has taken it.
async fn end(cx: &Cx<'_>, id: &str, s: &mut Session, outcome: &str, result: Value) {
    let Some(d) = &mut s.drive else { return };
    d.owed = Some((outcome.to_string(), result));
    d.owed_at = None;
    let cut = d.carry_on;
    s.idle_since = Instant::now();
    if !cut {
        keep(cx, id, s, None);
    }
    let Some(d) = &mut s.drive else { return };
    settle(cx, id, d).await;
}

async fn settle(cx: &Cx<'_>, id: &str, d: &mut Drive) {
    let Some((outcome, result)) = d.owed.clone() else {
        return;
    };
    if d.owed_at.is_some_and(|t| t.elapsed() < OWED_EVERY) {
        return;
    }
    d.owed_at = Some(Instant::now());
    let Some(token) = d.token.clone() else {
        d.owed = None;
        return;
    };
    match cx
        .client
        .drive_done(cx.repo, Some(cx.token), &token, &outcome, &result)
        .await
    {
        // Its checks are what comes next: no need to be told so.
        Ok(()) if outcome == "pr_opened" => d.out = Some(Due::Watch),
        Ok(()) => {}
        Err(RunDoneError::Stale) => tracing::warn!("{}: Direct Drive {id}: its run had ended already", cx.id),
        Err(RunDoneError::Other(e)) if e.code() == Some("bad_request") => {
            tracing::error!("{}: Direct Drive {id}: the store refused {outcome}: {e}", cx.id);
        }
        Err(RunDoneError::Other(e)) => {
            tracing::warn!("{}: Direct Drive {id}: {outcome} didn't reach the store: {e}", cx.id);
            return;
        }
    }
    d.token = None;
    d.owed = None;
}

/// Takes in the checks and the opened change of each ticket, and tells the store what it's still owed.
pub(super) async fn poll(cx: &Cx<'_>, ex: &mut Experts, pool: &mut LanePool) {
    let ended: Vec<(String, Over)> = (ex.sessions.iter())
        .filter_map(|(id, s)| Some((id.clone(), s.drive.as_ref()?.over?)))
        .collect();
    for (id, over) in ended {
        let Some(mut s) = ex.sessions.remove(&id) else { continue };
        tracing::info!("{}: Direct Drive {id}: over ({over:?})", cx.id);
        // Handed over or moved: what isn't pushed yet goes with it. The push failing keeps the session, and it is tried
        // again.
        if matches!(over, Over::Released | Over::Moved)
            && let Err(e) = park(cx, pool, &id, &mut s).await
        {
            tracing::warn!("{}: Direct Drive {id}: {e}", cx.id);
            ex.sessions.insert(id, s);
            continue;
        }
        helpers::stop_all(cx, pool, &id, &mut s).await;
        if let Some(lane) = s.lane {
            pool.release(lane, &cx.holder(&id));
        }
        if over == Over::Moved {
            // Its queued messages are the other computer's now: only this one's hold on them goes.
            cx.queue.let_go(&id);
            // Untold, the other computer begins after two minutes.
            if let Err(e) = cx.client.drive_let_go(cx.repo, Some(cx.token), &id).await {
                tracing::warn!("{}: Direct Drive {id}: couldn't say its work is pushed: {e}", cx.id);
            }
        } else {
            cx.queue.clear(&id).await;
        }
        forget(cx, &id);
    }
    for (id, s) in &mut ex.sessions {
        let Some(d) = &mut s.drive else { continue };
        settle(cx, id, d).await;
        if d.reopen.is_some_and(|t| s.stopped || Instant::now() >= t) {
            d.reopen = None;
            if !s.stopped {
                open(cx, s);
            }
            continue;
        }
        let done = match &d.step {
            Some(Step::Ready(t)) => t.is_finished(),
            Some(Step::Open(t)) => t.is_finished(),
            None => false,
        };
        if !done {
            continue;
        }
        s.detail = Detail::Idle;
        match s.drive.as_mut().and_then(|d| d.step.take()) {
            Some(Step::Ready(t)) => {
                let r = t.await.unwrap_or_else(|e| Err(format!("the checks crashed: {e}")));
                checked(cx, id, s, r).await;
            }
            Some(Step::Open(t)) => {
                let r = t.await.unwrap_or_else(|e| Err(format!("opening it crashed: {e}")));
                opened(cx, id, s, r).await;
            }
            None => {}
        }
    }
}

async fn checked(cx: &Cx<'_>, id: &str, s: &mut Session, r: Result<Ready, String>) {
    let ready = match r {
        Ok(ready) => ready,
        Err(why) => return stuck(cx, id, s, &format!("The change couldn't be checked: {why}")).await,
    };
    if s.stopped {
        return end(cx, id, s, "interrupted", json!({})).await;
    }
    // A message sent meanwhile goes first; its turn's end is checked again.
    if !s.queue.is_empty() {
        return;
    }
    let Some(d) = &mut s.drive else { return };
    if !ready.changed && d.sent && std::mem::take(&mut d.send_on) {
        d.ready = Some(ready);
        return open(cx, s);
    }
    if !ready.changed {
        if d.due {
            return stuck(
                cx,
                id,
                s,
                "Its change still can't merge, and the last turn changed nothing.",
            )
            .await;
        }
        return end(cx, id, s, "rested", json!({})).await;
    }
    if let Some(failures) = &ready.failures {
        return send_back(cx, id, s, failures).await;
    }
    d.ready = Some(ready);
    review(cx, id, s).await;
}

/// Has the session review its change, as the checks left it.
async fn review(cx: &Cx<'_>, id: &str, s: &mut Session) {
    let base = format!("origin/{}", cx.project.base_branch);
    let Some(d) = &mut s.drive else { return };
    let Some(ready) = &d.ready else { return };
    match expert::review_prompt(&s.request, &base, &ready.stat, &ready.diff, &ready.checks) {
        Ok(text) => {
            d.reviewing = true;
            if s.lane.is_none() {
                return;
            }
            begin_turn(cx, id, s, text, Pictures::default(), None);
        }
        Err(e) => stuck(cx, id, s, &format!("Its review couldn't start: {e:#}")).await,
    }
}

async fn opened(cx: &Cx<'_>, id: &str, s: &mut Session, r: Result<Opened, String>) {
    match r {
        Err(why) => {
            let Some(d) = &mut s.drive else { return };
            let Some(wait) = REOPEN.get(d.reopened).filter(|_| !s.stopped) else {
                d.reopened = 0;
                return stuck(cx, id, s, &format!("The change couldn't be opened: {why}")).await;
            };
            d.reopen = Some(Instant::now() + (*wait).min(cx.beat_every));
            d.reopened += 1;
            s.detail = Detail::Working;
            if d.reopened == 1 {
                cx.note(
                    id,
                    &s.lease,
                    &format!("The change couldn't be opened yet, trying again: {why}"),
                )
                .await;
            }
        }
        Ok(o) => {
            let head = o
                .head
                .or_else(|| s.drive.as_ref()?.ready.as_ref().map(|r| r.head.clone()));
            let mut result = json!({ "branch": s.branch, "prUrl": o.change.url, "prNumber": o.change.number });
            if let Some(head) = &head {
                result["head"] = json!(head);
                result["approved"] = json!(head);
            }
            if let Some(d) = &mut s.drive {
                d.reopened = 0;
                d.sent = true;
                d.sent_head = head;
            }
            end(cx, id, s, "pr_opened", result).await;
        }
    }
}

/// Reads what each open change waits for (every [`READ_EVERY`]), and whether its ticket is over.
pub(super) async fn read_out(cx: &Cx<'_>, ex: &mut Experts) {
    if ex.out_at.is_some_and(|t| t.elapsed() < READ_EVERY.min(cx.beat_every)) {
        return;
    }
    let ids: Vec<&str> = (ex.sessions.iter())
        .filter(|(_, s)| (s.drive.as_ref()).is_some_and(|d| d.sent && d.token.is_none() && d.over.is_none()))
        .map(|(id, _)| id.as_str())
        .collect();
    if ids.is_empty() {
        return;
    }
    let read = cx.client.drive_saved(cx.repo, Some(cx.token), Some(&ids)).await;
    let ids: Vec<String> = ids.into_iter().map(String::from).collect();
    ex.out_at = Some(Instant::now());
    let saved = match read {
        Ok(saved) => saved,
        Err(e) => {
            tracing::warn!("{}: couldn't read the open Direct Drive changes: {e}", cx.id);
            return;
        }
    };
    for id in ids {
        let Some(d) = ex.sessions.get_mut(&id).and_then(|s| s.drive.as_mut()) else {
            continue;
        };
        let found = saved.iter().find(|f| f.item.id == id);
        d.out = found.and_then(crate::backlog::drive::SavedDrive::due);
        // One the store didn't name is left alone: only its word ends a session.
        d.over = found.and_then(|f| over_of(f, &cx.agent.machine));
    }
}

impl Experts {
    /// A watch or merge of `piece` ended here: if its ticket is one of these, what comes next is read on the next pass.
    /// Whether it is.
    pub(in crate::orchestrator::driver) fn drive_moved(&mut self, piece: &str) -> bool {
        let ours = (self.sessions.iter()).any(|(id, s)| s.drive.is_some() && piece == format!("{id}-piece-1"));
        if ours {
            self.out_at = None;
        }
        ours
    }

    /// The open changes of this computer's tickets that wait to be watched or merged. Each is given once: it is due again
    /// only when the store next says so.
    pub(in crate::orchestrator::driver) fn take_drives_due(&mut self, due: Due) -> Vec<String> {
        (self.sessions.iter_mut())
            .filter_map(|(id, s)| s.drive.as_mut()?.out.take_if(|o| *o == due).map(|_| id.clone()))
            .collect()
    }
}

/// A line on the ticket's timeline.
pub(super) async fn note(cx: &Cx<'_>, id: &str, text: &str) {
    let text = crate::text::truncate_utf16(text.trim(), NOTE_MAX);
    if let Err(e) = cx
        .client
        .piece_note(cx.repo, Some(cx.token), &format!("{id}#1"), &text)
        .await
    {
        tracing::warn!(
            "{}: Direct Drive {id}: the history line didn't reach the store: {e}",
            cx.id
        );
    }
}

/// Beats the runs held; one the store says to stop is another's now: its turn is cut and its end not told.
pub(super) async fn beat(cx: &Cx<'_>, ex: &mut Experts) {
    let held: Vec<String> = (ex.sessions.values())
        .filter_map(|s| s.drive.as_ref()?.token().cloned())
        .collect();
    if held.is_empty() {
        return;
    }
    let verdicts = match cx.client.run_beat(cx.repo, Some(cx.token), &held).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("{}: the Direct Drive beat didn't reach the store: {e}", cx.id);
            return;
        }
    };
    for (id, s) in &mut ex.sessions {
        let Some(d) = &mut s.drive else { continue };
        if d.token().and_then(|t| verdicts.get(t)) == Some(&crate::backlog::runs::BeatVerdict::Stop) {
            tracing::warn!("{}: Direct Drive {id}: the store ended its run", cx.id);
            d.lose();
            if let Some(t) = &s.turn {
                t.stop.notify_one();
            }
        }
    }
}
