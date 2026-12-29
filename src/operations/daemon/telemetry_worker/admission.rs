//! Reserve async capacity before touching Tokio's blocking pool. Only one
//! submitted batch can occupy a blocking thread waiting for the SQLite writer.
use super::{MetricEvent, MetricsDbHandle};
use crate::metrics::attrs::attr_pos;
use crate::metrics::pos_encoded::sparse_get_string;
use crate::metrics::types::MetricEventId;
use crate::model::repository::metrics_db::{EvidenceWrite, MetricInbox};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, TryLockError};
use tokio::sync::Notify;
use tokio::sync::Semaphore;

static SLOTS: Semaphore = Semaphore::const_new(128);
static BYTES: Semaphore = Semaphore::const_new(32 * 1024 * 1024);
static WRITER: Semaphore = Semaphore::const_new(1);

static REPLAY: Semaphore = Semaphore::const_new(1);

pub(super) struct Admission {
    writer: MetricsDbHandle,
    inbox: Result<MetricInbox, String>,
    closing: AtomicBool,
    wake: Notify,
}

impl Admission {
    pub(super) fn start(writer: MetricsDbHandle) -> Arc<Self> {
        let inbox = writer
            .lock()
            .map_err(|_| "metrics writer unavailable".to_owned())
            .and_then(|db| db.metric_inbox());
        let this = Arc::new(Self {
            writer,
            inbox,
            closing: AtomicBool::new(false),
            wake: Notify::new(),
        });
        let worker = this.clone();
        tokio::spawn(async move {
            // Check for interrupted work on startup, even with uploads disabled.
            loop {
                if worker.is_closing() {
                    return;
                }
                match worker.replay().await {
                    Ok(()) => worker.wake.notified().await,
                    Err(error) => {
                        tracing::warn!(%error, "metric replay deferred");
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                }
            }
        });
        this
    }

    pub(super) fn is_closing(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    async fn replay(self: &Arc<Self>) -> Result<(), String> {
        let turn = REPLAY.acquire().await.map_err(|e| e.to_string())?;
        if self.is_closing() {
            return Err("metrics writer is shutting down".into());
        }
        let inbox = self.inbox.clone()?;
        let worker = self.clone();
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            inbox.drain(worker.writer, || worker.is_closing())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    pub(super) async fn fence(self: &Arc<Self>) -> Result<(), String> {
        // Wait for earlier admissions, but allow new submissions to stage
        // while this flush waits for compaction to release the main writer.
        drop(WRITER.acquire().await.map_err(|e| e.to_string())?);
        #[cfg(feature = "test-support")]
        if let Some(dir) = std::env::var_os("GIT_AI_TEST_VACUUM_GATE") {
            let _ = std::fs::create_dir(std::path::Path::new(&dir).join("awaiting"));
        }
        self.replay().await
    }

    pub(super) async fn stop(&self) {
        self.closing.store(true, Ordering::Release);
        self.wake.notify_one();
        // Wait for work already in flight. The committed backlog can be
        // arbitrarily slow to transfer and is safe to resume on startup.
        let _admissions = WRITER.acquire().await;
        let _replay = REPLAY.acquire().await;
    }
}

pub(super) async fn enqueue(
    admission: Option<Arc<Admission>>,
    events: Vec<MetricEvent>,
) -> Result<(), String> {
    if events.is_empty() {
        return Ok(());
    }
    let admission = admission.ok_or("metrics writer unavailable")?;
    let slot = SLOTS.try_acquire().map_err(|_| "metrics queue full")?;
    let priority = events
        .iter()
        .any(|event| {
            event.event_id == MetricEventId::SessionEvent as u16
                && sparse_get_string(&event.attrs, attr_pos::EXTERNAL_SESSION_ID)
                    .flatten()
                    .is_some_and(|id| !id.is_empty())
        })
        .then(EvidenceWrite::begin);
    let rows = events
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let size = u32::try_from(rows.iter().map(String::len).sum::<usize>())
        .map_err(|_| "metric batch too large")?;
    let bytes = BYTES
        .try_acquire_many(size)
        .map_err(|_| "metrics queue byte limit reached")?;
    let turn = WRITER.acquire().await.map_err(|e| e.to_string())?;
    if admission.is_closing() {
        return Err("metrics writer is shutting down".into());
    }
    tokio::task::spawn_blocking(move || {
        let _guards = (turn, slot, bytes);
        let inbox = admission.inbox.as_ref().map_err(Clone::clone)?;
        // A priority submission requests an interrupt, so wait for its own
        // commit before letting the caller issue an attributed commit.
        let result = if priority.is_some() {
            admission.writer.lock().map_err(TryLockError::Poisoned)
        } else {
            admission.writer.try_lock()
        };
        match result {
            Ok(mut db) => db.commit_submission(&rows).map_err(|e| e.to_string()),
            Err(TryLockError::Poisoned(_)) => Err("metrics writer unavailable".into()),
            Err(TryLockError::WouldBlock) => {
                inbox.stage(&rows).map_err(|e| e.to_string())?;
                admission.wake.notify_one();
                Ok(())
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}
