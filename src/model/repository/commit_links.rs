//! Independent, durable outbox for opt-in note/session links. There is no
//! in-memory fallback: a capture error must be visible to the caller.
use super::sqlite;
use rusqlite::{Connection, OptionalExtension, Result, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

pub(crate) struct Outbox(Connection);

#[derive(Clone, Debug)]
pub(crate) struct Link {
    pub sha: String,
    pub agent: String,
    pub session: String,
    pub parent: Option<String>,
}

pub(crate) struct Pending {
    pub id: i64,
    pub link: Link,
    pub event_time: String,
    pub payload: Option<String>,
    pub attempts: u32,
}

pub(crate) struct Batch {
    pub worktree: String,
    pub repository: String,
    pub rows: Vec<Pending>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct LinkStatus {
    pub remaining: usize,
    pub failed: usize,
    pub credential_blocked: usize,
    pub inactive: usize,
    pub capture_failures: usize,
    pub unavailable: bool,
}

impl LinkStatus {
    pub fn complete(&self) -> bool {
        self.remaining == 0 && self.capture_failures == 0 && !self.unavailable
    }
}

pub(crate) enum Delivery<'a> {
    Sent,
    Retry,
    Failed,
    Blocked(&'a str),
}

impl Outbox {
    pub fn open(path: &Path) -> Result<Self> {
        // Even the cache pragma can read the schema. Serialize setup from
        // that first read through COMMIT to avoid competing WAL upgrades
        // and concurrent attempts to create the schema.
        static SETUP: Mutex<()> = Mutex::new(());
        let _setup = sqlite::poisoned_lock(&SETUP);
        let conn = sqlite::open_with_memory_limits(path)?;
        conn.busy_timeout(Duration::from_millis(500))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            0 => conn.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS links(
                     id INTEGER PRIMARY KEY,
                     endpoint TEXT NOT NULL,
                     repository TEXT NOT NULL,
                     worktree TEXT NOT NULL,
                     agent TEXT NOT NULL,
                     session TEXT NOT NULL,
                     parent TEXT,
                     sha TEXT NOT NULL,
                     event_time TEXT NOT NULL,
                     payload TEXT,
                     state TEXT NOT NULL DEFAULT 'pending',
                     attempts INTEGER NOT NULL DEFAULT 0,
                     due INTEGER NOT NULL DEFAULT 0,
                     blocked_key TEXT,
                     UNIQUE(endpoint, repository, agent, session, sha)
                 );
                 CREATE INDEX IF NOT EXISTS next_delivery ON links(endpoint, state, due, id);
                 PRAGMA user_version=1;
                 COMMIT;",
            )?,
            1 => {}
            _ => return Err(rusqlite::Error::InvalidQuery),
        }
        Ok(Self(conn))
    }

    pub fn capture(
        &mut self,
        endpoint: &str,
        repository: &str,
        worktree: &str,
        time: &str,
        links: &[Link],
    ) -> Result<()> {
        // The daemon has one outbox. Queue local captures here so a slow
        // commit cannot exhaust the next capture's SQLite busy timeout.
        static CAPTURE: Mutex<()> = Mutex::new(());
        let _capture = sqlite::poisoned_lock(&CAPTURE);
        // Reserve the writer before reading. A deferred WAL snapshot cannot
        // wait for a concurrent delivery to finish when upgraded to a write.
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            // A 401 applies to the credential for the entire destination,
            // including notes captured after the original rejection.
            let blocked: Option<String> = tx
                .query_row(
                    "SELECT blocked_key FROM links WHERE endpoint=?1 AND state='blocked' LIMIT 1",
                    [endpoint],
                    |row| row.get(0),
                )
                .optional()?;
            let state = if blocked.is_some() {
                "blocked"
            } else {
                "pending"
            };
            let mut insert = tx.prepare(
                "INSERT INTO links(endpoint,repository,worktree,agent,session,parent,sha,event_time,state,blocked_key)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                 ON CONFLICT(endpoint,repository,agent,session,sha) DO NOTHING")?;
            for link in links {
                insert.execute(params![
                    endpoint,
                    repository,
                    worktree,
                    link.agent,
                    link.session,
                    link.parent,
                    link.sha,
                    time,
                    state,
                    blocked
                ])?;
            }
        }
        tx.commit()
    }

    /// Each pass operates on one repository. Retries always reuse prepared bytes.
    pub fn next(&self, endpoint: &str, key: &str, now: i64) -> Result<Option<Batch>> {
        self.0.execute(
            "UPDATE links SET state='pending', blocked_key=NULL, due=0
             WHERE endpoint=?1 AND state='blocked' AND blocked_key<>?2",
            params![endpoint, key],
        )?;
        let target: Option<(String, String)> = self.0.query_row(
            "SELECT worktree,repository FROM links WHERE endpoint=?1 AND state='pending' AND due<=?2
             ORDER BY due,id LIMIT 1", params![endpoint, now], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let Some((worktree, repository)) = target else {
            return Ok(None);
        };
        let mut query = self.0.prepare(
            "SELECT id,sha,agent,session,parent,event_time,payload,attempts FROM links
             WHERE endpoint=?1 AND state='pending' AND due<=?2 AND worktree=?3 AND repository=?4
             ORDER BY due,id LIMIT 64",
        )?;
        let rows = query
            .query_map(params![endpoint, now, worktree, repository], |r| {
                Ok(Pending {
                    id: r.get(0)?,
                    link: Link {
                        sha: r.get(1)?,
                        agent: r.get(2)?,
                        session: r.get(3)?,
                        parent: r.get(4)?,
                    },
                    event_time: r.get(5)?,
                    payload: r.get(6)?,
                    attempts: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(Batch {
            worktree,
            repository,
            rows,
        }))
    }

    /// Commit the exact event bytes before attempting transport.
    pub fn prepare(&mut self, rows: &[Pending]) -> Result<()> {
        let tx = self.0.transaction()?;
        {
            let mut insert =
                tx.prepare("UPDATE links SET payload=?1 WHERE id=?2 AND payload IS NULL")?;
            for row in rows {
                insert.execute(params![row.payload, row.id])?;
            }
        }
        tx.commit()
    }

    pub fn record(&mut self, rows: &[Pending], result: Delivery<'_>, now: i64) -> Result<()> {
        let (state, blocked) = match result {
            Delivery::Sent => ("sent", None),
            Delivery::Retry => ("pending", None),
            Delivery::Failed => ("failed", None),
            Delivery::Blocked(key) => ("blocked", Some(key)),
        };
        let tx = self.0.transaction()?;
        {
            let mut save = tx.prepare(
                "UPDATE links SET state=?1,blocked_key=?2,due=?3,attempts=attempts+1
                 WHERE id=?4 AND state='pending'",
            )?;
            for row in rows {
                let delay = (2i64 << row.attempts.min(10)).min(900);
                save.execute(params![state, blocked, now + delay, row.id])?;
            }
        }
        if let (Some(key), Some(first)) = (blocked, rows.first()) {
            tx.execute(
                "UPDATE links SET state='blocked',blocked_key=?1
                 WHERE endpoint=(SELECT endpoint FROM links WHERE id=?2) AND state='pending'",
                params![key, first.id],
            )?;
        }
        tx.commit()
    }

    pub fn inspect(path: &Path, endpoint: &str) -> Result<LinkStatus> {
        let connection = sqlite::open_with_flags_and_memory_limits(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        connection.busy_timeout(Duration::from_millis(125))?;
        Self(connection).status(endpoint)
    }

    pub fn status(&self, endpoint: &str) -> Result<LinkStatus> {
        self.0.query_row(
            "SELECT count(*) FILTER(WHERE endpoint=?1),
                    count(*) FILTER(WHERE endpoint=?1 AND state='failed'),
                    count(*) FILTER(WHERE endpoint=?1 AND state='blocked'),
                    count(*) FILTER(WHERE endpoint<>?1)
             FROM links WHERE state<>'sent'",
            [endpoint],
            |r| {
                Ok(LinkStatus {
                    remaining: r.get(0)?,
                    failed: r.get(1)?,
                    credential_blocked: r.get(2)?,
                    inactive: r.get(3)?,
                    ..LinkStatus::default()
                })
            },
        )
    }
}

impl std::fmt::Display for LinkStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} remaining, {} failed, {} credential-blocked, {} inactive, {} capture failures{}",
            self.remaining,
            self.failed,
            self.credential_blocked,
            self.inactive,
            self.capture_failures,
            if self.unavailable {
                ", outbox unavailable"
            } else {
                ""
            }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(sha: &str) -> Link {
        Link {
            sha: sha.to_owned(),
            agent: "codex".to_owned(),
            session: "session".to_owned(),
            parent: None,
        }
    }

    #[test]
    fn simultaneous_first_opens_keep_both_captures() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..8 {
            let path = tmp.path().join(format!("links-{i}.db"));
            // Delivery can see the new file before capture finishes setting up WAL.
            std::fs::write(&path, []).unwrap();
            let start = std::sync::Barrier::new(2);
            let capture = |sha| {
                start.wait();
                let mut db = Outbox::open(&path).expect("open the outbox");
                db.capture("endpoint", "repo", "root", "1", &[link(sha)])
            };
            std::thread::scope(|scope| -> Result<()> {
                let other = scope.spawn(|| capture("second"));
                capture("first")?;
                other.join().unwrap()
            })?;
            assert_eq!(Outbox::inspect(&path, "endpoint")?.remaining, 2);
        }
        Ok(())
    }

    #[test]
    fn simultaneous_captures_do_not_depend_on_sqlite_waiting() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("links.db");
        let mut first = Outbox::open(&path)?;
        let mut second = Outbox::open(&path)?;
        // Model a slow writer exhausting the other connection's busy timeout
        // without making the test depend on wall-clock delays.
        first.0.busy_timeout(Duration::ZERO)?;
        second.0.busy_timeout(Duration::ZERO)?;
        let start = std::sync::Barrier::new(2);
        let capture = |db: &mut Outbox, sha| {
            start.wait();
            db.capture("endpoint", "repo", "root", "1", &[link(sha)])
        };
        std::thread::scope(|scope| -> Result<()> {
            let other = scope.spawn(|| capture(&mut second, "second"));
            capture(&mut first, "first")?;
            other.join().unwrap()
        })?;
        drop((first, second));

        let batch = Outbox::open(&path)?.next("endpoint", "key", 0)?.unwrap();
        let mut shas: Vec<_> = batch.rows.iter().map(|row| row.link.sha.as_str()).collect();
        shas.sort_unstable();
        assert_eq!(shas, ["first", "second"]);
        Ok(())
    }

    #[test]
    fn capture_reports_persistent_writer_contention() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("links.db");
        let mut capture = Outbox::open(&path)?;
        let writer = Outbox::open(&path)?;
        writer.0.execute_batch("BEGIN IMMEDIATE")?;
        let error = capture
            .capture("endpoint", "repo", "root", "1", &[link("first")])
            .unwrap_err();
        assert_eq!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        writer.0.execute_batch("ROLLBACK")?;
        assert_eq!(capture.status("endpoint")?.remaining, 0);
        Ok(())
    }

    #[test]
    fn capture_waits_for_delivery_before_reading_credential_state() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("links.db");
        let mut capture = Outbox::open(&path)?;
        let delivery = Outbox::open(&path)?;
        capture.capture("endpoint", "repo", "root", "1", &[link("first")])?;
        delivery.0.execute_batch(
            "BEGIN IMMEDIATE;
             UPDATE links SET state='blocked', blocked_key='old';",
        )?;
        // Finish the competing write exactly when capture encounters the lock.
        capture.0.busy_handler(Some(move |attempt| {
            attempt == 0 && delivery.0.execute_batch("COMMIT").is_ok()
        }))?;
        capture.capture("endpoint", "repo", "root", "2", &[link("second")])?;
        assert_eq!(capture.status("endpoint")?.credential_blocked, 2);
        assert!(capture.next("endpoint", "old", 0)?.is_none());
        assert_eq!(capture.next("endpoint", "new", 0)?.unwrap().rows.len(), 2);
        Ok(())
    }
}
