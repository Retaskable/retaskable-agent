//! A session this agent forgot (docs/specs/expert-chat.md, "Picked up again"): sessions are held in memory, so a restart
//! drops them and their lease lapses, but the store keeps the item with who started it, and the branch is kept. The
//! person's next message (or their ending it) takes the item again, as a parked session on its branch.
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
    // An engine or model picked at Start isn't kept in the store, so a session this agent forgot comes back on the
    // default: a restart losing a pick this way is a known gap, not something a person is likely to hit (expert-chat.md
    // section 16's picks are new, and "Picked up again" is itself a restart recovering what it still can).
    let mut s = Session::new(
        started_by,
        item,
        &found.title,
        claim.token,
        claim.item,
        request,
        None,
        None,
    );
    s.from_branch = true;
    s.picked_up = true;
    ex.sessions.insert(item.to_string(), s);
    Ok(false)
}

/// The message the first turn of a picked-up session starts with: its conversation is gone, so what it was asked and
/// where its work is go ahead of `text`.
pub(super) fn first_message(s: &Session, text: &str) -> String {
    format!(
        "You are carrying on a session that was cut off; its conversation is gone. It was asked:\n\n{}\n\nIts work so \
         far is on this branch: look at the log and what it changed before you answer. The person's message now:\n\n{text}",
        s.request.trim()
    )
}
