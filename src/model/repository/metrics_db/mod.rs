//! Metrics storage for local history and offline buffering.
//!
//! Every metric event is stored here. `delivered_ts IS NULL` means the row is
//! still pending upload; delivered rows are retained as the local history.
//! Server handles idempotency.

use crate::error::GitAiError;
use rusqlite::Connection;
use std::sync::{Mutex, OnceLock};

mod backfill;
pub(crate) mod checkpoint_turns;
mod compaction;
mod dequeue;
mod event_writes;
mod inbox;
pub(crate) use inbox::MetricInbox;
mod recovery_queries;
mod reingestion;
mod schema;
pub(crate) mod skill_turns;
pub(crate) mod skill_usage;
mod status_queries;
mod token_retention;
mod token_usage;
pub(crate) mod token_window;
pub use token_usage::TokenBatch;
mod types;
mod upload_queue;
mod vacuum;
pub(crate) use vacuum::EvidenceWrite;

pub(crate) use event_writes::METADATA_BACKFILL_BATCH_SIZE;
pub(crate) use reingestion::MetricsReingestScope;
pub use types::{MetricHistoryRecord, MetricMetadataBackfillSummary, MetricRecord, MetricsStatus};

// Re-exports used by integration and unit tests within this module tree.
#[cfg(test)]
pub(crate) use dequeue::RETRYABLE_METRIC_IDS_SQL;
#[cfg(test)]
pub(crate) use recovery_queries::NS_PER_SECOND;
#[cfg(test)]
pub(crate) use schema::MAX_METRIC_UPLOAD_ATTEMPTS;
#[cfg(test)]
pub(crate) use upload_queue::METRIC_PROCESSING_LOCK_TIMEOUT_SECS;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests_backfill;
#[cfg(test)]
mod tests_compaction;
#[cfg(test)]
mod tests_dequeue_bytes;
#[cfg(test)]
mod tests_event_writes;
#[cfg(test)]
mod tests_recovery_queries;
#[cfg(test)]
mod tests_schema;
#[cfg(test)]
mod tests_status_queries;
#[cfg(test)]
mod tests_upload_queue;

/// Global database singleton
static METRICS_DB: OnceLock<Mutex<MetricsDatabase>> = OnceLock::new();

/// Database wrapper for metrics storage
pub struct MetricsDatabase {
    conn: Connection,
}

impl MetricsDatabase {
    /// Get or initialize the global database
    pub fn global() -> Result<&'static Mutex<MetricsDatabase>, GitAiError> {
        let db_mutex = METRICS_DB.get_or_init(|| match Self::new() {
            Ok(db) => Mutex::new(db),
            Err(e) => {
                eprintln!("[Error] Failed to initialize metrics database: {}", e);
                Mutex::new(
                    Self::new_fallback().expect("Failed to create fallback metrics database"),
                )
            }
        });

        Ok(db_mutex)
    }
}
