//! Stream processing module for tracking and reading AI agent streams.
//!
//! This module provides:
//! - Watermarking strategies for incremental stream processing
//! - SQLite database for stream cursor tracking and state persistence
//! - Error types for stream processing failures
//!
//! # Architecture
//!
//! The streams module is designed to work with the daemon worker to:
//! 1. Track stream files for multiple AI agents (Claude Code, Cursor, etc.)
//! 2. Maintain processing state via watermarks (byte offsets, record indices, timestamps)
//! 3. Emit telemetry events from stream data
//!
//! # Example
//!
//! ```ignore
//! use crate::operations::streams::{StreamsDatabase, StreamRecord};
//! use crate::model::stream_watermark::{ByteOffsetWatermark, WatermarkStrategy};
//!
//! // Open database
//! // Note: the file is still named "transcripts-db" for backwards compatibility.
//! let db = StreamsDatabase::open("~/.git-ai/transcripts-db")?;
//!
//! // Create stream record with watermark
//! let stream = StreamRecord {
//!     session_id: "session-123".to_string(),
//!     tool: "claude-code".to_string(),
//!     stream_path: "/path/to/transcript.jsonl".to_string(),
//!     stream_format: StreamFormat::ClaudeJsonl,
//!     watermark_type: WatermarkType::ByteOffset,
//!     watermark_value: "0".to_string(),
//!     // ... other fields
//! };
//! db.insert_stream(&stream)?;
//!
//! // Process transcript and store the watermark the reader returned
//! // ... read and process transcript ...
//! let watermark = ByteOffsetWatermark::new(1024);
//! db.update_watermark("session-123", "transcript", "/path/to/file", &watermark)?;
//! ```

pub mod agent;
pub mod agents;
pub(crate) mod bounded_json;
pub(crate) mod jsonl_scan;
pub mod model_extraction;
pub(crate) mod reader;
pub(crate) mod sqlite_budget;
pub mod sweep;
pub(crate) mod timestamp;
pub(crate) mod token_ingest;
pub mod token_usage;

/// Recheck opt-in with fresh config for every read, without starting Git.
pub(crate) fn transcript_collection_allowed(work_dir: Option<&std::path::Path>) -> bool {
    use crate::operations::git::repository::{
        discover_repository_policy_location_no_git_exec, load_repository_policy_context_no_git_exec,
    };

    let Some(dir) = work_dir else {
        return false;
    };
    let config = crate::config::Config::fresh();
    config.has_allowed_repositories()
        && discover_repository_policy_location_no_git_exec(dir)
            .and_then(|location| load_repository_policy_context_no_git_exec(&location))
            .is_ok_and(|policy| policy.is_collection_allowed(&config))
}

// Re-export main types for convenient access. Watermark strategies are pure
// value types owned by `model`; re-exported here for convenient stream access.
pub use crate::model::repository::streams_db::{StreamRecord, StreamsDatabase};
pub use crate::model::stream_types::{StreamBatch, StreamError};
pub use crate::model::stream_watermark::{
    ByteOffsetWatermark, HybridWatermark, RecordIndexWatermark, TimestampCursorWatermark,
    TimestampWatermark, WatermarkStrategy, WatermarkType,
};
