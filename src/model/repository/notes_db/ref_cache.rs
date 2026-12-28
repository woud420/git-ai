//! Only a SQLite fallback read can establish this provenance. HTTP cache and
//! queue writes clear it. Older unscoped cache rows remain ineligible.
use super::{NotesDatabase, unix_now};
use crate::error::GitAiError;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

fn origin(common_dir: &Path) -> String {
    let digest = Sha256::digest(common_dir.as_os_str().as_encoded_bytes());
    format!("refs-cache/v1/{}", crate::hex::encode(&digest))
}

impl NotesDatabase {
    pub(crate) fn cache_ref_notes(
        &mut self,
        common_dir: &Path,
        notes: &[(String, String)],
    ) -> Result<(), GitAiError> {
        let source = origin(common_dir);
        let now = unix_now();
        let tx = self.conn.transaction()?;
        {
            // Another writer may have supplied the same commit after the miss.
            let mut insert = tx.prepare_cached(
                "INSERT INTO notes (commit_sha,content,synced,origin,created_at,updated_at,last_sync_at)
                 VALUES (?1,?2,1,?3,?4,?4,?4) ON CONFLICT(commit_sha) DO NOTHING",
            )?;
            for (oid, content) in notes {
                insert.execute(params![oid, content, source, now])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Maintenance must fail on a primary database error, never use the
    /// global singleton's best-effort fallback database.
    pub(crate) fn open_primary_for_reconciliation() -> Result<Self, GitAiError> {
        Self::new()
    }

    pub(crate) fn reconcile_ref_note(
        &mut self,
        common_dir: &Path,
        oid: &str,
        expected: Option<&str>,
        replacement: Option<&str>,
    ) -> Result<bool, GitAiError> {
        let source = origin(common_dir);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state: Option<(String, bool)> = tx
            .query_row(
                "SELECT content, origin=?2 AND synced=1 AND processing_started_at IS NULL
             FROM notes WHERE commit_sha=?1",
                params![oid, source],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if matches!(state, Some((_, false))) || state.as_ref().map(|s| s.0.as_str()) != expected {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to change a primary, queued, unverified or concurrently modified note",
            )
            .into());
        }
        if replacement == expected {
            return Ok(false);
        }
        if let Some(content) = replacement {
            let now = unix_now();
            tx.execute(
                "INSERT INTO notes (commit_sha,content,synced,origin,created_at,updated_at,last_sync_at)
                 VALUES (?1,?2,1,?3,?4,?4,?4)
                 ON CONFLICT(commit_sha) DO UPDATE SET content=excluded.content,
                     updated_at=excluded.updated_at,last_sync_at=excluded.last_sync_at",
                params![oid, content, source, now],
            )?;
        } else {
            tx.execute(
                "DELETE FROM notes WHERE commit_sha=?1 AND origin=?2",
                params![oid, source],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_unchanged_hit_from_the_same_repository_can_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = NotesDatabase::open_at_path(&dir.path().join("cache")).unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let oid = "1".repeat(40);
        db.cache_ref_notes(&a, &[(oid.clone(), "initial".to_owned())])
            .unwrap();
        assert!(
            db.reconcile_ref_note(&b, &oid, Some("initial"), None)
                .is_err()
        );
        db.reconcile_ref_note(&a, &oid, Some("initial"), Some("later"))
            .unwrap();
        assert!(
            db.reconcile_ref_note(&a, &oid, Some("initial"), None)
                .is_err()
        );
        db.cache_ref_notes(&a, &[(oid.clone(), "stale".to_owned())])
            .unwrap();
        assert_eq!(db.get_note(&oid).unwrap().as_deref(), Some("later"));
        db.upsert_note(&oid, "queued").unwrap();
        db.cache_ref_notes(&a, &[(oid.clone(), "stale".to_owned())])
            .unwrap();
        assert!(
            db.reconcile_ref_note(&a, &oid, Some("queued"), None)
                .is_err()
        );
        assert_eq!(db.get_note(&oid).unwrap().as_deref(), Some("queued"));
        assert_eq!(db.count_pending_uploadable().unwrap(), 1);
    }
}
