//! On-disk state under `.retaskable/`: each project's `projects/<id>/state.json`, and this
//! computer's `machine.json` (agent-settings.md section 3; TypeScript's `MachineStore`).
mod flow;
mod kept_repo_id;
mod machine;
mod project;
mod smoke_state;

use anyhow::Result;
use serde_json::{Map, Value};

pub use flow::{BuiltTryout, FlowRecord, TryOut};
pub use kept_repo_id::saved_repo_id;
pub use machine::MachineStore;
pub use project::{PieceRunCheckpoint, RunRecord, Store};
pub use smoke_state::{SmokeState, SmokeStatus};

/// A state file's top-level object; other valid JSON reads as empty.
fn parse_object(text: &str) -> Result<Map<String, Value>> {
    match serde_json::from_str(text)? {
        Value::Object(map) => Ok(map),
        _ => Ok(Map::new()),
    }
}
