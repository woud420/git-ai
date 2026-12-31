//! Daily maintenance uses its own connection and never takes the event writer lock.
use super::MetricsDatabase;
use crate::error::GitAiError;
use crate::model::token_usage::Key;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::time::Duration;

const DAY: u64 = 86_400_000;
pub(super) const DETAIL_MS: u64 = 90 * DAY;
pub(super) const HISTORY_MS: u64 = 365 * DAY;
const LIMIT: usize = 256;

impl MetricsDatabase {
    pub(crate) fn token_cleanup_in(&self, now: u64) -> rusqlite::Result<Duration> {
        // Most new installs have no ledger. Do not write a scheduling row
        // or enumerate transcripts just because the daemon started.
        let empty: bool = self.conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM token_usage_sources)
                AND NOT EXISTS(SELECT 1 FROM token_usage_buckets)
                AND NOT EXISTS(SELECT 1 FROM token_usage_retired)",
            [],
            |row| row.get(0),
        )?;
        if empty {
            return Ok(Duration::from_millis(DAY));
        }
        let last: Option<u64> = self
            .conn
            .query_row(
                "SELECT CAST(value AS INTEGER) FROM schema_metadata WHERE key='token_cleanup_ms'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let delay = last
            .filter(|&t| t <= now)
            .map_or(0, |t| DAY.saturating_sub(now - t));
        Ok(Duration::from_millis(delay))
    }

    /// The caller yields between chunks. The delete trigger retires the key
    /// in the same transaction, leaving its contribution in the bucket.
    pub(crate) fn prune_token_history(&mut self, now: u64) -> rusqlite::Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut left = LIMIT;
        left -= tx.execute(
            "DELETE FROM token_usage_entries WHERE entry IN (
                SELECT entry FROM token_usage_entries WHERE timestamp_ms < ?1
                ORDER BY timestamp_ms LIMIT ?2)",
            params![now.saturating_sub(DETAIL_MS), left],
        )?;
        let before = now.saturating_sub(HISTORY_MS);
        left -= tx.execute(
            "DELETE FROM token_usage_buckets WHERE (bucket_ms,tool,model,catalog) IN (
                SELECT bucket_ms,tool,model,catalog FROM token_usage_buckets
                WHERE bucket_ms < ?1 ORDER BY bucket_ms LIMIT ?2)",
            params![before, left],
        )?;
        left -= tx.execute(
            "DELETE FROM token_usage_retired WHERE entry IN (
                SELECT entry FROM token_usage_retired WHERE bucket_ms < ?1
                ORDER BY bucket_ms LIMIT ?2)",
            params![before, left],
        )?;
        tx.commit()?;
        Ok(left == 0)
    }

    /// Mark positive observations first. Any live copy protects the source
    /// even if an older registered path for the same session disappeared.
    pub(crate) fn observe_token_sources(
        &mut self,
        sources: &[Key],
        now: u64,
    ) -> rusqlite::Result<()> {
        if sources.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for source in sources {
            tx.prepare_cached(
                "UPDATE token_usage_sources SET observed_ms=max(observed_ms,?1), missing_since_ms=NULL
                 WHERE source=?2",
            )?.execute(params![now, source.as_slice()])?;
        }
        tx.commit()
    }

    /// Only a complete registry scan establishes absence. A source may
    /// still own recent entries, e.g. after clock skew or a cleanup backlog.
    pub(crate) fn finish_token_cleanup(
        &mut self,
        now: u64,
        scanned: bool,
    ) -> rusqlite::Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut left = LIMIT;
        if scanned {
            left -= tx.execute(
                "UPDATE token_usage_sources SET missing_since_ms=?1 WHERE source IN (
                    SELECT source FROM token_usage_sources WHERE missing_since_ms IS NULL
                    AND observed_ms < ?1 ORDER BY observed_ms LIMIT ?2)",
                params![now, left],
            )?;
            left -= tx.execute(
                "DELETE FROM token_usage_sources WHERE source IN (
                    SELECT source FROM token_usage_sources s WHERE missing_since_ms < ?1
                    AND NOT EXISTS (SELECT 1 FROM token_usage_entries e WHERE e.source=s.source)
                    ORDER BY missing_since_ms LIMIT ?2)",
                params![now.saturating_sub(DETAIL_MS), left],
            )?;
        }
        if left != 0 {
            tx.execute(
                "INSERT OR REPLACE INTO schema_metadata(key,value) VALUES('token_cleanup_ms',?1)",
                [now.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(left == 0)
    }

    pub(crate) fn token_maintenance_connection() -> Result<Self, GitAiError> {
        let db = Self::new()?;
        db.conn.busy_timeout(Duration::ZERO)?;
        Ok(db)
    }
}

#[cfg(test)]
mod tests;
