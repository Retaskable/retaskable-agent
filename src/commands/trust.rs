//! `set_trust { trust: "full" | "guarded" | "ask" }` (auto-projects.md section 5.2): the computer owner, freshly signed in on
//! the site, sets this computer's trust level for its projects' commands. Accepted as `approve_commands` is: only from the
//! owner (`issuedBy` is this computer's `gh` login). The level is saved to `config.json` unless `RETASKABLE_TRUST` pins it.
//! Raising it applies it to the versions already waiting, and the hello is sent again so the site sees the new level.
use serde_json::{Value, json};

use super::{Command, nack};
use crate::config;
use crate::trust::Trust;
use crate::view::AgentView;

/// Why a `set_trust` is refused while the environment sets the level.
pub const PINNED: &str = "This computer's trust level is set on the computer (RETASKABLE_TRUST).";

pub(super) fn set_trust(cmd: &Command, view: &AgentView) -> Value {
    let Some(level) = cmd.args.get("trust").and_then(Value::as_str).and_then(Trust::parse) else {
        return nack(&cmd.id, "set_trust needs trust: full, guarded or ask.".into());
    };
    if view.owner().as_deref() != Some(cmd.issued_by.as_str()) {
        return nack(&cmd.id, "Only this computer's owner can set its trust level.".into());
    }
    let (Some(dir), Some(env)) = (view.settings.dir(), view.settings.env()) else {
        return nack(&cmd.id, "This computer can't save its settings from here.".into());
    };
    if env.get("RETASKABLE_TRUST").is_some() {
        return nack(&cmd.id, PINNED.into());
    }
    let saved = config::save_machine_settings(dir, |obj| {
        obj.insert("trust".to_string(), json!(level.name()));
    });
    if let Err(e) = saved {
        return nack(&cmd.id, format!("Couldn't save the trust level: {e:#}"));
    }
    let gates = view.item_commands.gates();
    if gates.trust().reread(dir, env) {
        gates.sweep();
    }
    view.settings.fire();
    json!({ "type": "ack", "id": cmd.id, "result": { "trust": level.name() } })
}
