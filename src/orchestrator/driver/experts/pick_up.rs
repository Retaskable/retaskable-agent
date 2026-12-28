//! A session this agent forgot (docs/specs/expert-chat.md, "Picked up again"): sessions are held in memory, so a restart
//! drops them and their lease lapses, but the store keeps the item with who started it, and the branch is kept. The
//! person's next message (or their ending it) takes the item again, as a parked session on its branch, on the engine
//! and model its transcripts say it started on.
use super::*;
use crate::backlog::ItemStatus;
use crate::backlog::expert::SavedExpert;

/// Takes session `item` again when this agent doesn't have it and the store does. Nothing happens for an item that is no
/// open session: the command is then refused as one for a session that isn't here. An `Err` is why it can't be had.
/// `Ok(true)`: the store has it skipped already, which is all a `discard` (pressed twice) asks for.
pub(super) async fn pick_up(
    cx: &Cx<'_>,
    ex: &mut Experts,
    item: &str,
    by: &str,
    discard: bool,
) -> Result<bool, String> {
    if ex.sessions.contains_key(item) || ex.owed.contains_key(item) || !expert::is_session_id(item) {
        return Ok(false);
    }
    if item.starts_with(expert::DRIVE_PREFIX) {
        let saved = (cx.client.drive_saved(cx.repo, Some(cx.token), Some(&[item])).await)
            .map_err(|e| format!("Couldn't read the session from the backlog store: {e}"))?;
        let Some(found) = saved.into_iter().find(|f| f.item.id == item) else {
            return Ok(false);
        };
        let head = found.sent_head();
        let Some(d) = found.direct_drive else { return Ok(false) };
        if let Some(why) = expert::driver_refusal(&d.started_by, by) {
            return Err(why);
        }
        if discard && found.item.status == ItemStatus::Skipped {
            return Ok(true);
        }
        if found.item.status != ItemStatus::Building {
            return Err(format!("{item} is finished. Start another session from it."));
        }
        if d.machine != cx.agent.machine {
            return Err(format!("{item} is driven on {}.", d.machine));
        }
        drive::take_in(cx, ex, found.item, d, head);
        return Ok(false);
    }
    let saved = (cx.client.expert_saved(cx.repo, Some(cx.token), item).await)
        .map_err(|e| format!("Couldn't read the session from the backlog store: {e}"))?;
    let Some(SavedExpert {
        item: found,
        expert: Some(started_by),
    }) = saved
    else {
        return Ok(false);
    };
    // Its change is open (or merged): the item goes on as any other, not as a session.
    if found.pr_url.is_some() || found.detail.as_deref() == Some(expert::SHIPPED) {
        return Ok(false);
    }
    // Before it is claimed: someone else's message takes nothing.
    if let Some(why) = expert::driver_refusal(&started_by, by) {
        return Err(why);
    }
    if discard && found.status == ItemStatus::Skipped {
        return Ok(true);
    }
    let claim = (cx.client.claim_held(cx.repo, Some(cx.token), item, &cx.agent).await)
        .map_err(|e| format!("The session couldn't be picked up again: {e}"))?;
    tracing::info!("{}: expert {item}: picked up again", cx.id);
    let request = found.remaining.unwrap_or_else(|| found.title.clone());
    let mut s = Session::new(started_by, item, &found.title, claim.token, claim.item, request);
    // It goes on on the engine and model it started on.
    if let Some((engine, model)) = cx.host.started_on(cx.project, item) {
        s.engine = engine;
        s.model = model;
    }
    s.from_branch = true;
    s.picked_up = true;
    ex.sessions.insert(item.to_string(), s);
    Ok(false)
}

/// The message the first turn of a picked-up session starts with: its conversation is gone, so what it was asked and
/// where its work is go ahead of `text`.
pub(super) fn first_message(s: &Session, text: &str) -> String {
    let work = if s.source_root {
        "Its work so far is in this folder, beside the person's own: look at the log and what is uncommitted"
    } else {
        "Its work so far is on this branch: look at the log and what it changed"
    };
    format!(
        "You are carrying on a session that was cut off; its conversation is gone. It was asked:\n\n{}\n\n{work} before you \
         answer. The person's message now:\n\n{text}",
        s.request.trim()
    )
}
