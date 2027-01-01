//! A child in the computer owner's care driving a Direct Drive session (docs/specs/direct-drive.md section 8): the age
//! the hub puts on `drive_start`, the capability the hello lists so that a hub sends it, and what the session is told.
use anyhow::Result;
use serde_json::Value;

use crate::prompt::render_prompt;

/// What the hello's `capabilities` lists once `drive_start` takes `viewerAge` (Retaskable.com's `shared/viewerAge.ts`).
pub const VIEWER_AGE_CAPABILITY: &str = "viewer_age";
/// The oldest the hub names: at 18 a member is in nobody's care.
pub const VIEWER_AGE_MAX: u8 = 17;
/// The variable a session's tools read the age from: pi's memosy-images extension clamps every picture to it
/// (memosy.ai-brain `docs/specs/12-viewer-age.md` section 5).
pub const ENV: &str = "MEMOSY_VIEWER_AGE";
/// `prompts/drive-child.md`: what a child's session is told ahead of its usual head.
const CHILD_TEMPLATE: &str = include_str!("../../prompts/drive-child.md");

/// `viewerAge` as the hub sends it: whole years 0 to 17, `None` when it isn't there (an adult), or why it's refused.
pub fn viewer_age_of(arg: Option<&Value>) -> Result<Option<u8>, String> {
    match arg {
        None | Some(Value::Null) => Ok(None),
        Some(v) => (v.as_u64().filter(|n| *n <= u64::from(VIEWER_AGE_MAX)))
            .map(|n| Some(n as u8))
            .ok_or_else(|| format!("viewerAge must be 0 to {VIEWER_AGE_MAX}")),
    }
}

/// The picture rule for the person's band, the gateway's own: under 13, and 13 to 17.
fn pictures_rule(age: u8) -> &'static str {
    if age < 13 {
        "everyone fully clothed: no underwear, swimwear or undressed bodies."
    } else {
        "no underwear or undressed bodies; swimwear is fine."
    }
}

/// What a child's session is told before its usual head: who it's for, and what that asks of it.
pub fn child_head(age: u8) -> Result<String> {
    render_prompt(
        CHILD_TEMPLATE,
        &[("age", age.to_string()), ("pictures", pictures_rule(age).to_string())],
    )
}

/// The variables a session runs with of its own: the age, when a child drives it; nothing otherwise.
pub fn env(age: Option<u8>) -> Vec<(String, String)> {
    age.map(|a| (ENV.to_string(), a.to_string())).into_iter().collect()
}
