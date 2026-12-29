//! A transcript sweep cannot publish its watermark until its evidence commits.
//! Let that work preempt maintenance without waiting on the metrics mutex.
use rusqlite::Connection;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static PENDING: AtomicUsize = AtomicUsize::new(0);

#[must_use]
pub(crate) struct EvidenceWrite(());

impl EvidenceWrite {
    pub(crate) fn begin() -> Self {
        PENDING.fetch_add(1, Ordering::AcqRel);
        Self(())
    }
}

impl Drop for EvidenceWrite {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, Ordering::AcqRel);
    }
}

fn pending() -> bool {
    PENDING.load(Ordering::Acquire) != 0
}

pub(super) fn rebuild(conn: &mut Connection) -> rusqlite::Result<()> {
    #[cfg(feature = "test-support")]
    let mut gate = std::env::var_os("GIT_AI_TEST_VACUUM_GATE");
    conn.progress_handler(
        10_000,
        Some(move || {
            #[cfg(feature = "test-support")]
            if let Some(dir) = gate.take() {
                return pause_inside_vacuum(std::path::Path::new(&dir));
            }
            pending()
        }),
    )?;
    let result = conn.execute_batch("VACUUM");
    let removed = conn.progress_handler(0, None::<fn() -> bool>);
    result.and(removed.map(|_| ()))
}

// A pinned WAL reader can keep TRUNCATE in SQLite's busy handler for
// longer than the recovery preflight. Progress callbacks do not run there.
// Retain the normal wait budget for readers that clear without new evidence.
pub(super) fn checkpoint(conn: &Connection) -> rusqlite::Result<bool> {
    let timeout: u64 = conn.pragma_query_value(None, "busy_timeout", |r| r.get(0))?;
    let budget = Duration::from_millis(timeout);
    let started = Instant::now();
    conn.busy_timeout(budget.min(Duration::from_millis(50)))?;
    let result = loop {
        let row = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            r.get::<_, i64>(0)
        });
        match row {
            Ok(0) => break Ok(true),
            Ok(_) if pending() || started.elapsed() >= budget => break Ok(false),
            Ok(_) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => break Err(error),
        }
    };
    let restored = conn.busy_timeout(budget);
    let done = result?;
    restored?;
    Ok(done)
}

// Never re-enter SQLite from a VM callback. Only a dedicated test daemon
// receives the gate directory. A lost test process cannot strand its writer.
#[cfg(feature = "test-support")]
fn pause_inside_vacuum(dir: &std::path::Path) -> bool {
    if std::fs::create_dir(dir.join("entered")).is_err() {
        return true;
    }
    let release = dir.join("release");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !release.exists() {
        if pending() || Instant::now() >= deadline {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pending()
}
