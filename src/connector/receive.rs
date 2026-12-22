//! What the connector does with a message from the hub, and how an answer goes on the wire.
use super::*;

/// The answer to a message from the hub, if it needs one. A command is checked and run (commands.rs), and said on the console;
/// `work_available` wakes the project's run loop; `watch` has a session's live steps sent (watching.rs); everything else is nothing to act on yet.
pub(super) fn receive(
    text: &str,
    cloud: &Cloud,
    project: &str,
    seen: &mut Seen,
    pending: &mut HashMap<String, commands::Command>,
    watching: &mut Watching,
    log: &impl Fn(String),
) -> Option<Value> {
    let msg: Value = serde_json::from_str(text).ok()?;
    match msg.get("type").and_then(Value::as_str) {
        Some("command") => {}
        Some("work_available") => {
            // Only wakes the project's run loop; nothing runs and nothing is answered.
            cloud.view.work.wake(project);
            return None;
        }
        Some(kind @ ("watch" | "unwatch")) => {
            let session = msg.get("sessionId").and_then(Value::as_str)?;
            // Logged, so a session whose steps don't show can be told apart from one nobody asked to watch.
            log(format!("{kind} {session}"));
            if kind == "watch" {
                watching.watch(session);
            } else {
                watching.unwatch(session);
            }
            return None;
        }
        Some("organisations_changed") => {
            // Their organisations, a plan or one of their projects' place changed: ask again now. A new project is among
            // them (auto-projects.md section 4.1 in Retaskable.com): the eligible list is read again too, so its stub and hub come now.
            cloud.organisations_due.notify_one();
            cloud.view.stubs.check_again();
            return None;
        }
        Some("owner_role") => {
            // The owner's role on the project: Allowed to release needs an admin (`release_gate`). It wakes the hello.
            if let Some(role) = msg.get("role").and_then(crate::release_gate::Role::read) {
                cloud.view.settings.gate().set_role(project, role);
            }
            return None;
        }
        Some("bug_reports") => {
            if let Some(bugs) = cloud.bugs.get(project) {
                bugs.consent_said(&msg);
            }
            return None;
        }
        Some("suggestions" | "suggestion_done") => {
            if let Some(bugs) = cloud.bugs.get(project) {
                bugs.ask_answered(&msg);
            }
            return None;
        }
        Some("bug_reported") => {
            if let Some(bugs) = cloud.bugs.get(project) {
                bugs.answered(&msg);
            }
            return None;
        }
        _ => return None,
    }
    let id = msg
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 200)?;
    let field = |k: &str| {
        msg.get(k)
            .and_then(Value::as_str)
            .map(|s| truncate(s, 100))
            .unwrap_or_else(|| "?".into())
    };
    let mut args = msg.get("args").cloned().unwrap_or(Value::Null);
    commands::drop_foreign_ids(
        msg.get("name").and_then(Value::as_str),
        &mut args,
        cloud.view.item_commands.organisations.is_primary(&cloud.url),
    );
    let cmd = commands::Command {
        id: id.to_string(),
        name: field("name"),
        args,
        issued_by: field("issuedBy"),
        issued_at: msg.get("issuedAt").and_then(Value::as_i64).unwrap_or(0),
        expires_at: msg.get("expiresAt").and_then(Value::as_i64).unwrap_or(0),
    };
    let answer = if commands::is_release_page(&cmd.name) && !cloud.view.item_commands.cloud.is_primary(&cloud.url) {
        commands::refuse_other_cloud(&cmd)
    } else {
        commands::run(&cmd, project, seen, &cloud.view, cloud.exit.as_ref(), &cloud.dir)
    };
    if answer.get("type").and_then(Value::as_str) == Some(commands::PENDING) {
        // The loop settles it with the store and sends the ack or nack through `outbound`; it's said then.
        pending.insert(cmd.id.clone(), cmd);
        return None;
    }
    let outcome = if answer.get("type").and_then(Value::as_str) == Some("ack") {
        "done".to_string()
    } else {
        answer.get("reason").and_then(Value::as_str).unwrap_or("?").to_string()
    };
    settled(&cmd, &outcome, log);
    Some(answer)
}

/// What the hub takes of an answer: a `nack`'s reason is at most 2000 characters (`shared/cloud.ts`, counted in
/// UTF-16 units as JavaScript does), and the hub drops a longer one whole, leaving its command waiting.
pub(crate) fn on_the_wire(mut msg: Value) -> Value {
    const REASON_MAX: usize = 2000;
    if msg.get("type").and_then(Value::as_str) == Some("nack")
        && let Some(reason) = msg.get("reason").and_then(Value::as_str)
        && reason.encode_utf16().count() > REASON_MAX
    {
        let mut units = 0;
        let cut: String = reason
            .chars()
            .take_while(|c| {
                units += c.len_utf16();
                units <= REASON_MAX
            })
            .collect();
        msg["reason"] = Value::String(cut);
    }
    msg
}

pub(super) fn settled(cmd: &commands::Command, outcome: &str, log: &impl Fn(String)) {
    log(format!("{} from {}: {outcome}", cmd.name, cmd.issued_by));
}

/// An `ack` or `nack` the loop sent for a command that was pending: said like one answered at once.
pub(super) fn settle_pending(pending: &mut HashMap<String, commands::Command>, msg: &Value, log: &impl Fn(String)) {
    let id = msg.get("id").and_then(Value::as_str).unwrap_or_default();
    if let Some(cmd) = pending.remove(id) {
        let outcome = msg.get("reason").and_then(Value::as_str).unwrap_or("done");
        settled(&cmd, outcome, log);
    }
}
