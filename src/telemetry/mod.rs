//! The agent's event log and watchdog (docs/specs/agent-telemetry.md).
pub mod debounce;
pub mod event;
pub mod events;
pub mod measure;
pub mod report;
pub mod start_stats;
pub mod watchdog;

pub use debounce::Telemetry;
pub use event::{Body, Entry, Event};
pub use events::{
    EventLog, KEEP_DAYS, MAX_TEXT, RECENT_MS, clean, day_file, epoch_ms, now_ms, now_ms_u64, now_secs, now_secs_u64,
    prune, read_events, scrub,
};
pub use report::{find_item, flag, parse_since, read_all, report_text, why_text};
pub use start_stats::{read_start_stats, start_stats_text};
