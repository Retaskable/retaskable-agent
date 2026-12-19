//! The Map (docs/specs/app-map.md): a snapshot of a repository checkout worked out by plain code, the parts of the application
//! with their sizes, the arrows between them (imports) and what looks unused. Pure functions over a folder and its git history;
//! the model's words ([`label`]) and the store op ([`send`]) are added around it, never inside.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub mod builder;
pub mod cli;
pub mod files;
pub mod health;
pub mod imports;
pub mod label;
pub mod manifests;
pub mod parts;
pub mod runs_on;
pub mod send;
pub mod svg;

/// The most a build may take.
pub const BUDGET: Duration = Duration::from_secs(60);
/// A file nothing imports is "may be unused" once untouched this long.
pub const UNUSED_DAYS: i64 = 60;
/// The most unused files one part lists.
pub const UNUSED_MAX: usize = 50;

/// The limits a part may carry (`budget`): every one optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb: Option<u64>,
}

/// What something outside the code measured (`measured`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Measured {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_pct: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb: Option<u64>,
}

/// Limits the model proposed for a part that has none (shown dashed until a person uses them).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposed {
    pub lines: u64,
    pub deps: u64,
}

/// The machine a part runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Machine {
    Phone,
    Cloud,
    Computer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    App,
    Service,
    Library,
    Data,
    Outside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Ok,
    Near,
    Over,
    Unbudgeted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub id: String,
    pub name: String,
    pub about: String,
    pub kind: Kind,
    /// Where it runs, when the builder could tell (never for an outside thing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<Machine>,
    pub paths: Vec<String>,
    pub lines: u64,
    pub files: u64,
    pub deps: u64,
    pub test_lines: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Limits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured: Option<Measured>,
    pub unused: Vec<String>,
    pub health: Health,
    /// The model's proposed limits; not part of the store's shape until it takes it (docs/specs/app-map.md section 3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed: Option<Proposed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arrow {
    pub from: String,
    pub to: String,
    pub label: String,
    pub count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub lines: u64,
    pub files: u64,
    pub deps: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub v: u32,
    pub commit: String,
    /// Milliseconds since the epoch.
    pub at: i64,
    pub parts: Vec<Part>,
    pub arrows: Vec<Arrow>,
    pub totals: Totals,
}

#[derive(Debug)]
pub enum MapError {
    /// The folder can't be read.
    NoRepo(String),
    /// The 60 second budget ran out before the picture was whole.
    TimedOut,
}

impl std::fmt::Display for MapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MapError::NoRepo(why) => write!(f, "could not read the code: {why}"),
            MapError::TimedOut => write!(f, "reading the code took longer than {} seconds", BUDGET.as_secs()),
        }
    }
}

impl std::error::Error for MapError {}

/// What a build is given.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub root: PathBuf,
    /// Now, in milliseconds: the snapshot's `at`, and what "60 days" counts back from.
    pub now_ms: i64,
    pub budget: Duration,
    /// People's limits and measured numbers by part id, when the caller has them.
    pub limits: BTreeMap<String, Limits>,
    pub measured: BTreeMap<String, Measured>,
}

impl BuildOptions {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            now_ms: chrono::Utc::now().timestamp_millis(),
            budget: BUDGET,
            limits: BTreeMap::new(),
            measured: BTreeMap::new(),
        }
    }
}

/// The time left of a build.
#[derive(Debug, Clone, Copy)]
pub struct Deadline(Instant);

impl Deadline {
    pub fn after(d: Duration) -> Self {
        Self(Instant::now() + d)
    }
    pub fn expired(&self) -> bool {
        Instant::now() >= self.0
    }
}

pub use builder::build;
