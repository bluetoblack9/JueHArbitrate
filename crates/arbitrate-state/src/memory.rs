//! Persistent project memory, decay policy, and Dream cadence.

mod cadence;
mod project;
mod score;
mod types;

pub use cadence::{
    DEFAULT_DREAM_EVERY_DAYS, DEFAULT_DREAM_EVERY_SESSIONS, DreamState, DueResult, ENV_AUTO_DREAM,
    ENV_AUTO_DREAM_DAYS, ENV_AUTO_DREAM_SESSIONS, auto_dream_enabled, auto_dream_enabled_from,
};
pub use project::{
    ObservationWrite, ProjectMemory, is_valid_project_id, parse_project_id_marker,
    resolve_memory_project_id,
};
pub use score::{
    ARCHIVE_STALE_PERSISTENCE_SECS, ARCHIVE_THRESHOLD, AUTO_PROMOTE_OBSERVATIONS,
    AUTO_PROMOTE_RECALLS, AUTO_SOURCED_GRACE_PERIOD_SECS, DEFAULT_HALF_LIFE_SECS,
    ENV_HALF_LIFE_DAYS, GC_ARCHIVE_REASON, GRACE_PERIOD_SECS, GcReport, STALENESS_THRESHOLD,
    half_life_from_env, half_life_from_str, score,
};
pub use types::{Entry, IndexEntry, Manifest, MemoryError, ObserveStats};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_JSONL_LINE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_M_INDEX_TOKENS: usize = 1500;

const SECS_PER_DAY: i64 = 86_400;
