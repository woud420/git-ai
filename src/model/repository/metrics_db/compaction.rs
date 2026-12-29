//! Explicit daemon maintenance. The telemetry writer owns the complete
//! prune / vacuum / checkpoint sequence. Recovery reads use a separate WAL
//! connection and do not wait for the writer mutex.
use super::*;
use crate::model::daemon_control::MetricsCompaction;
use crate::model::repository::sqlite::open_with_flags_and_memory_limits;
use rusqlite::{ErrorCode, OpenFlags};
use std::path::Path;

static RECOVERY: OnceLock<Mutex<MetricsDatabase>> = OnceLock::new();

impl MetricsDatabase {
    /// Install a reader at daemon startup. A failed open leaves recovery on
    /// the existing handle and disables explicit maintenance for this process.
    pub(crate) fn prepare_daemon_reader(
        writer: &'static Mutex<Self>,
    ) -> Result<&'static Mutex<Self>, String> {
        let path = Self::database_path().map_err(|e| e.to_string())?;
        let reader = writer
            .lock()
            .map_err(|_| "metrics writer unavailable")?
            .open_recovery_reader(&path)?;
        Ok(RECOVERY.get_or_init(|| Mutex::new(reader)))
    }

    pub(crate) fn recovery_handle() -> Result<&'static Mutex<Self>, GitAiError> {
        RECOVERY.get().map_or_else(Self::global, Ok)
    }

    pub(super) fn open_recovery_reader(&self, path: &Path) -> Result<Self, String> {
        let actual = self.conn.path().ok_or("metrics database has no path")?;
        let expected = path
            .canonicalize()
            .map_err(|_| "metrics database is unavailable")?;
        if Path::new(actual).canonicalize().ok().as_ref() != Some(&expected) {
            return Err("cannot compact the fallback metrics database".into());
        }
        let conn = open_with_flags_and_memory_limits(
            expected,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| e.to_string())?;
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .map_err(|e| e.to_string())?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err("metrics recovery requires WAL mode".into());
        }
        Ok(Self { conn })
    }

    pub(crate) fn compact(&mut self, days: u32) -> Result<MetricsCompaction, String> {
        if RECOVERY.get().is_none() {
            return Err("metrics recovery reader unavailable. Check the metrics database and restart the daemon.".into());
        }
        self.compact_with(days, super::vacuum::rebuild)
    }

    pub(super) fn compact_with(
        &mut self,
        days: u32,
        vacuum: impl FnOnce(&mut Connection) -> rusqlite::Result<()>,
    ) -> Result<MetricsCompaction, String> {
        if days == 0 {
            return Err("metrics_retention_days must be positive".into());
        }
        let now = crate::model::clock::now_secs();
        let deleted = self
            .prune_expired_metrics(now, days)
            .map_err(|error| match error {
                GitAiError::SqliteError(sql) => storage_error(sql, 0),
                other => other.to_string(),
            })?;
        let sql_error = |error| storage_error(error, deleted);
        self.conn
            .pragma_update(None, "auto_vacuum", "FULL")
            .map_err(sql_error)?;
        // The page cache limit does not bound a MEMORY-backed VACUUM copy.
        // No TEMP objects live on this writer. Restore its normal policy even
        // when the rebuild fails, while retaining the original SQLite error.
        let previous: i64 = self
            .conn
            .pragma_query_value(None, "temp_store", |row| row.get(0))
            .map_err(sql_error)?;
        self.conn
            .pragma_update(None, "temp_store", "FILE")
            .map_err(sql_error)?;
        let rebuilt = vacuum(&mut self.conn);
        let restored = self.conn.pragma_update(None, "temp_store", previous);
        rebuilt.and(restored).map_err(sql_error)?;
        if !super::vacuum::checkpoint(&self.conn).map_err(sql_error)? {
            return Err(format!(
                "deleted {deleted} event(s), but the WAL is busy. Close other readers and retry compaction."
            ));
        }
        Ok(MetricsCompaction { days, deleted })
    }
}

fn storage_error(error: rusqlite::Error, deleted: usize) -> String {
    if error.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) {
        format!(
            "deleted {deleted} event(s), but compaction yielded to recovery evidence. Retry `git-ai metrics-db compact` when idle."
        )
    } else if error.sqlite_error_code() == Some(ErrorCode::DiskFull) {
        format!(
            "disk full after deleting {deleted} event(s). Free at least twice the database size and retry `git-ai metrics-db compact`."
        )
    } else {
        format!("metrics compaction failed after deleting {deleted} event(s): {error}")
    }
}
