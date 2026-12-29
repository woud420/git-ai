//! Spill only while the daemon writer is occupied. The two files have
//! independent transactions. Retire strictly in FIFO order so one receipt
//! in the destination suffices even if the process dies between commits.
use super::MetricsDatabase;
use crate::error::GitAiError;
use crate::model::repository::sqlite::open_with_flags_and_memory_limits;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone)]
pub(crate) struct MetricInbox(PathBuf);

impl MetricsDatabase {
    pub(crate) fn metric_inbox(&self) -> Result<MetricInbox, String> {
        let expected = Self::database_path()
            .map_err(|e| e.to_string())?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let actual = self.conn.path().ok_or("metrics database has no path")?;
        if Path::new(actual).canonicalize().ok().as_ref() != Some(&expected) {
            return Err("cannot stage metrics for a fallback database".into());
        }
        let mut path = expected.into_os_string();
        path.push(".pending");
        Ok(MetricInbox(path.into()))
    }

    pub(crate) fn commit_submission(&mut self, rows: &[String]) -> Result<(), GitAiError> {
        let tx = self.conn.transaction()?;
        Self::insert_rows(&tx, rows, None)?;
        tx.commit()?;
        self.cleanup_after_submission();
        Ok(())
    }

    fn cleanup_after_submission(&mut self) {
        // Returning an insertion error after commit invites a duplicate retry.
        if let Err(error) = self.prune_old_metrics_if_due() {
            tracing::warn!(%error, "metrics committed but retention cleanup failed");
        }
    }

    fn apply_head(&mut self, token: &str, rows: &[String]) -> Result<(), GitAiError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "INSERT INTO schema_metadata(key,value) VALUES('metrics_inbox_receipt',?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value
             WHERE schema_metadata.value<>excluded.value",
            [token],
        )?;
        if changed != 0 {
            Self::insert_rows(&tx, rows, None)?;
        }
        tx.commit()?;
        Ok(())
    }
}

impl MetricInbox {
    fn open(&self) -> Result<Connection, GitAiError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let result = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&self.0);
            if let Err(e) = result
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(e.into());
            }
        }
        let conn = open_with_flags_and_memory_limits(
            &self.0,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        // A pinned inbox reader must not keep the metrics writer locked
        // for SQLite's default busy timeout. Failed transfers are retryable.
        conn.busy_timeout(std::time::Duration::from_millis(50))?;
        // A 64 MiB ceiling at the default 4 KiB page size. An unsuccessful
        // INSERT (including SQLITE_FULL) is never a successful admission.
        conn.execute_batch(
            "PRAGMA synchronous=FULL;
             PRAGMA max_page_count=16384;
             CREATE TABLE IF NOT EXISTS pending(
                 seq INTEGER PRIMARY KEY, token TEXT UNIQUE NOT NULL, payload TEXT NOT NULL
             );",
        )?;
        Ok(conn)
    }

    pub(crate) fn stage(&self, rows: &[String]) -> Result<(), GitAiError> {
        self.open()?.execute(
            "INSERT INTO pending(token,payload) VALUES(hex(randomblob(16)),?1)",
            params![serde_json::to_string(rows)?],
        )?;
        Ok(())
    }

    pub(crate) fn drain(
        &self,
        writer: &Mutex<MetricsDatabase>,
        closing: impl Fn() -> bool,
    ) -> Result<(), String> {
        if !self.0.try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        let mut inbox = self.open().map_err(|e| e.to_string())?;
        // Only one consumer. Bound a flush to the backlog it observed.
        // New arrivals notify the worker for a subsequent pass.
        let count: i64 = inbox
            .query_row("SELECT count(*) FROM pending", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        for _ in 0..count {
            // Never hold the inbox transaction while waiting for VACUUM.
            let mut db = writer.lock().map_err(|_| "metrics writer unavailable")?;
            if closing() {
                return Err("metrics writer is shutting down".into());
            }
            if !Self::transfer(&mut inbox, &mut db).map_err(|e| e.to_string())? {
                return Ok(());
            }
            db.cleanup_after_submission();
        }
        Ok(())
    }

    fn transfer(inbox: &mut Connection, db: &mut MetricsDatabase) -> Result<bool, GitAiError> {
        let tx = inbox.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let head: Option<(i64, String, String)> = tx
            .query_row(
                "SELECT seq,token,payload FROM pending ORDER BY seq LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((seq, token, payload)) = head else {
            return Ok(false);
        };
        let rows: Vec<String> = serde_json::from_str(&payload)?;
        // Sync the WAL before deleting the only durable copy in the inbox.
        let prior: i64 = db
            .conn
            .pragma_query_value(None, "synchronous", |r| r.get(0))?;
        db.conn.pragma_update(None, "synchronous", "FULL")?;
        let applied = db.apply_head(&token, &rows);
        let restored = db.conn.pragma_update(None, "synchronous", prior);
        applied?;
        restored?;
        tx.execute("DELETE FROM pending WHERE seq=?1", [seq])?;
        tx.commit()?;
        Ok(true)
    }
}
