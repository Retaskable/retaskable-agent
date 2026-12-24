//! Running a session and reading back what it did, the same way whichever AI tool drives it,
//! following docs/specs/engines/02-the-engine-layer.md and `agent/src/engines/` in Retaskable.com
//! (the ground truth this is porting). The runner stays one engine-neutral piece (`runner.rs`);
//! what differs per tool sits behind the `Engine` interface (`engine.rs`), with Claude Code
//! (`claude.rs`), Cursor (`cursor.rs`), pi (`pi.rs`), Codex (`codex.rs`), OpenCode (`opencode.rs`) and smart-coder (`smart_coder.rs`) all built, and which one a session uses
//! looked up by `choose::engine_for` (docs/specs/engines/03-choosing-the-engine.md) — the
//! orchestrator/pool that actually spawns sessions through this is still a later item.
pub mod all_local;
pub mod choose;
pub mod claude;
mod claude_local;
pub mod codex;
pub mod cursor;
pub mod engine;
mod json_result;
pub(crate) use json_result::split_json;
pub mod model_slots;
pub mod opencode;
pub mod pi;
pub mod place;
pub mod resolve;
pub mod runner;
pub mod smart_coder;
pub mod start_rules;
pub mod steer;
pub mod summarize;
pub mod transcripts;

pub use choose::{Role, engine_for, has_lane_engines, lane_engine, other_engine_lanes, program_of, start_engine};
pub use engine::{
    Effort, Engine, EngineId, EngineReader, EphemeralSessionConfig, EventKind, SessionEvent, SessionResult,
    SessionSpec, SessionStart, describe_failure, engine_id_from_str, ephemeral_readonly_spec, is_signed_out,
    signed_out_text,
};
pub use place::{Placement, cursor_model_for, place};
pub use runner::{
    CouldNotStart, Said, TranscriptSink, Watch, engine_of, run_session, run_session_steered, run_session_tracked,
};
pub use transcripts::{StartedOn, Transcript, first_started_on, read_transcripts, started_on};
