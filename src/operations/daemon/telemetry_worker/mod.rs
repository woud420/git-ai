//! Daemon-side telemetry worker that batches and dispatches events.
//!
//! Runs inside the daemon process using tokio. Accumulates telemetry envelopes
//! and CAS payloads, then flushes them to their destinations every 3 seconds.

mod admission;
mod buffer;
mod cas_flush;
mod checkpoint_turns;
mod compaction;
mod daemon_log_upload;
mod metrics_flush;
mod notes_flush;
mod posthog;
mod sentry;

use crate::config::get_or_create_distinct_id;
use crate::error::GitAiError;
use crate::metrics::MetricEvent;
use crate::model::api_types::DaemonLogEvent;
use crate::model::daemon_control::CasSyncPayload;
use crate::model::telemetry::TelemetryEnvelope;
use buffer::TelemetryBuffer;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{Duration, Instant, sleep_until};

use cas_flush::flush_cas;
use daemon_log_upload::{
    DAEMON_LOG_HEARTBEAT_INTERVAL, daemon_heartbeat_event, daemon_log_upload_enabled,
    daemon_run_id, dispatch_daemon_log_upload,
};
pub(crate) use daemon_log_upload::{EmergencyLogUploadStatus, upload_emergency_daemon_log};
use metrics_flush::{
    METRICS_UPLOAD_AVAILABLE, count_pending_metrics_for_await, flush_pending_metrics,
    metrics_store, spawn_metrics_metadata_backfill, store_metrics_in_db_with,
};
use notes_flush::{flush_notes_for_await, flush_notes_with};
use posthog::PostHogSink;
use sentry::SentrySink;

// Re-export for `telemetry_worker_tests.rs` (accessed via `super::telemetry_worker::flush_pending_metric_records_with`).
#[cfg(test)]
pub(super) use metrics_flush::flush_pending_metric_records_with;
// Re-export for `actor_coordinator_control.rs` (accessed via `crate::operations::daemon::telemetry_worker::flush_notes_global`).
pub use notes_flush::flush_notes_global;

const FLUSH_INTERVAL: Duration = Duration::from_secs(3);

// Type aliases for the static mutex handles used throughout this module and its sub-modules.
type MetricsDbHandle =
    &'static std::sync::Mutex<crate::model::repository::metrics_db::MetricsDatabase>;
type NotesDbHandle = &'static std::sync::Mutex<crate::model::repository::notes_db::NotesDatabase>;
type InternalDbHandle =
    &'static std::sync::Mutex<crate::model::repository::internal_db::InternalDatabase>;

/// Result of a telemetry flush cycle.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FlushStatus {
    /// Approximate number of metrics still awaiting upload.
    pub metrics_remaining: usize,
    /// Approximate number of notes still eligible for upload.
    pub notes_remaining: usize,
}

enum FlushRequest {
    Notes,
    Await(tokio::sync::oneshot::Sender<FlushStatus>),
}

struct MetricsReingestRequest {
    from_ts: Option<u32>,
    to_ts: Option<u32>,
    completion: tokio::sync::oneshot::Sender<Result<usize, String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlushMode {
    Periodic,
    Await,
}

/// Resolved store handles passed to `spawn_telemetry_worker`.
///
/// Constructed once in `run_daemon` so the flush loop never calls `::global()`.
/// `Copy` because all fields are `'static` references.
#[derive(Clone, Copy)]
pub struct TelemetryStores {
    pub metrics: MetricsDbHandle,
    pub notes: NotesDbHandle,
    pub internal: InternalDbHandle,
}

/// The optional local evidence indexes these exact rows. Keep them together
/// until the writer assigns their SQLite IDs in a single transaction.
pub(crate) struct LocalMetricBatch {
    pub events: Vec<String>,
    pub codex_items: Option<crate::model::repository::metrics_db::checkpoint_turns::ItemBatch>,
}

/// Handle for submitting telemetry directly within the daemon process.
#[derive(Clone)]
pub struct DaemonTelemetryWorkerHandle {
    checkpoint_tx: Option<tokio::sync::mpsc::Sender<checkpoint_turns::Message>>,
    buffer: Arc<Mutex<TelemetryBuffer>>,
    flush_tx: tokio::sync::mpsc::UnboundedSender<FlushRequest>,
    metrics_reingest_tx: tokio::sync::mpsc::UnboundedSender<MetricsReingestRequest>,
    // None only for new_noop() in tests; production always sets Some.
    stores: Option<TelemetryStores>,
    admission: Option<Arc<admission::Admission>>,
}

impl DaemonTelemetryWorkerHandle {
    #[cfg(test)]
    pub fn new_noop() -> Self {
        let (flush_tx, _flush_rx) = tokio::sync::mpsc::unbounded_channel();
        let (metrics_reingest_tx, _metrics_reingest_rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            buffer: Arc::new(Mutex::new(TelemetryBuffer::new())),
            flush_tx,
            metrics_reingest_tx,
            checkpoint_tx: None,
            stores: None,
            admission: None,
        }
    }

    /// Submit telemetry envelopes for batched processing.
    pub async fn submit_telemetry(&self, envelopes: Vec<TelemetryEnvelope>) -> Result<(), String> {
        let (buffered_envelopes, metric_events) = split_metric_envelopes(envelopes);
        // A failed metric admission makes the entire request retryable.
        admission::enqueue(self.admission.clone(), metric_events).await?;
        if !buffered_envelopes.is_empty() {
            self.buffer
                .lock()
                .await
                .ingest_envelopes(buffered_envelopes);
        }

        Ok(())
    }

    /// Submit CAS records for batched upload.
    pub async fn submit_cas(&self, records: Vec<CasSyncPayload>) {
        self.buffer.lock().await.ingest_cas(records);
    }

    /// Submit daemon diagnostic events for batched upload.
    pub async fn submit_daemon_logs(&self, events: Vec<DaemonLogEvent>) {
        if events.is_empty() {
            return;
        }
        self.buffer.lock().await.ingest_daemon_logs(events);
    }

    /// Request an immediate telemetry flush and wait for the worker to complete.
    pub async fn flush_and_wait(&self) -> Result<FlushStatus, GitAiError> {
        if let Some(admission) = &self.admission {
            admission.fence().await.map_err(GitAiError::Generic)?;
        }
        self.drain_checkpoint_turns().await;
        let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
        self.flush_tx
            .send(FlushRequest::Await(completion_tx))
            .map_err(|_| GitAiError::Generic("telemetry worker has stopped".to_string()))?;
        completion_rx
            .await
            .map_err(|_| GitAiError::Generic("telemetry flush was cancelled".to_string()))
    }

    /// Reset matching retained metrics in the serialized telemetry loop.
    pub async fn reingest_metrics(
        &self,
        from_ts: Option<u32>,
        to_ts: Option<u32>,
    ) -> Result<usize, String> {
        let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
        self.metrics_reingest_tx
            .send(MetricsReingestRequest {
                from_ts,
                to_ts,
                completion: completion_tx,
            })
            .map_err(|_| "telemetry worker has stopped".to_string())?;
        completion_rx
            .await
            .map_err(|_| "metrics reingestion was cancelled".to_string())?
    }

    /// Returns the current number of metrics waiting for upload.
    ///
    /// Used by the transcript worker for backpressure: if SQLite pending rows
    /// are above a threshold, the worker yields to let the flush loop drain
    /// them. Returns `usize::MAX` when the metrics DB lock is contended, so
    /// callers default to "wait" rather than "push more".
    pub fn metrics_buffer_len(&self) -> usize {
        if !METRICS_UPLOAD_AVAILABLE.load(std::sync::atomic::Ordering::Relaxed) {
            return 0;
        }

        match metrics_store(self.stores) {
            Ok(db) => match db.try_lock() {
                Ok(db) => db.count_retryable().unwrap_or(usize::MAX),
                Err(_) => usize::MAX,
            },
            Err(_) => 0,
        }
    }

    /// Queue notes on the same worker as await. A leased row stops being
    /// eligible for dequeue before the server receives the upload.
    pub fn request_notes_flush(&self) {
        let _ = self.flush_tx.send(FlushRequest::Notes);
    }

    /// Submit telemetry envelopes synchronously (best-effort, non-blocking).
    ///
    /// Used by the daemon process's own `observability::log_*()` calls which
    /// cannot go through the control socket (the daemon can't connect to itself).
    /// Uses `try_lock()` to avoid blocking the caller if the buffer is contested.
    pub fn submit_telemetry_sync(&self, envelopes: Vec<TelemetryEnvelope>) {
        let (buffered_envelopes, metric_events) = split_metric_envelopes(envelopes);
        if !buffered_envelopes.is_empty()
            && let Ok(mut buf) = self.buffer.try_lock()
        {
            buf.ingest_envelopes(buffered_envelopes);
        }

        if !metric_events.is_empty()
            && let Err(e) = store_metrics_in_db_with(metrics_store(self.stores), &metric_events)
        {
            tracing::warn!(%e, "telemetry: failed to persist daemon metrics locally");
        }
    }

    /// Submit daemon diagnostic events synchronously (best-effort, non-blocking).
    pub fn submit_daemon_logs_sync(&self, events: Vec<DaemonLogEvent>) {
        if events.is_empty() {
            return;
        }
        if let Ok(mut buf) = self.buffer.try_lock() {
            buf.ingest_daemon_logs(events);
        }
    }
}

/// Global handle for the daemon's in-process telemetry worker.
///
/// Set once when the daemon spawns its telemetry worker, allowing
/// `observability::log_*()` functions to route events directly into
/// the worker buffer when running inside the daemon process.
static DAEMON_INTERNAL_TELEMETRY: std::sync::OnceLock<DaemonTelemetryWorkerHandle> =
    std::sync::OnceLock::new();

/// Register the daemon's in-process telemetry worker handle.
/// Called once during daemon startup after `spawn_telemetry_worker()`.
pub fn set_daemon_internal_telemetry(handle: DaemonTelemetryWorkerHandle) {
    let _ = DAEMON_INTERNAL_TELEMETRY.set(handle);
}

/// Submit telemetry from within the daemon process.
/// Returns true if the handle was available and envelopes were submitted.
pub fn submit_daemon_internal_telemetry(envelopes: Vec<TelemetryEnvelope>) -> bool {
    if let Some(handle) = DAEMON_INTERNAL_TELEMETRY.get() {
        submit_daemon_internal_telemetry_with_handle(handle.clone(), envelopes);
        true
    } else {
        false
    }
}

fn submit_daemon_internal_telemetry_with_handle(
    handle: DaemonTelemetryWorkerHandle,
    envelopes: Vec<TelemetryEnvelope>,
) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move {
            if let Err(error) = handle.submit_telemetry(envelopes).await {
                tracing::warn!(%error, "daemon telemetry admission failed");
            }
        });
    } else {
        handle.submit_telemetry_sync(envelopes);
    }
}

fn split_metric_envelopes(
    envelopes: Vec<TelemetryEnvelope>,
) -> (Vec<TelemetryEnvelope>, Vec<MetricEvent>) {
    let mut buffered_envelopes = Vec::new();
    let mut metric_events = Vec::new();

    for envelope in envelopes {
        match envelope {
            TelemetryEnvelope::Metrics { events } => metric_events.extend(events),
            other => buffered_envelopes.push(other),
        }
    }

    (buffered_envelopes, metric_events)
}

/// Submit daemon diagnostic events from within the daemon process.
/// Returns true if the handle was available and events were submitted.
pub fn submit_daemon_internal_daemon_logs(events: Vec<DaemonLogEvent>) -> bool {
    if let Some(handle) = DAEMON_INTERNAL_TELEMETRY.get() {
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let handle = handle.clone();
            runtime.spawn(async move {
                handle.submit_daemon_logs(events).await;
            });
        } else {
            handle.submit_daemon_logs_sync(events);
        }
        true
    } else {
        false
    }
}

/// Spawn the telemetry worker task. Returns a handle for submitting events.
///
/// The worker flushes every 3 seconds. `stores` is resolved once by the caller
/// so the flush loop never calls `::global()` at runtime.
pub fn spawn_telemetry_worker(stores: TelemetryStores) -> DaemonTelemetryWorkerHandle {
    let buffer = Arc::new(Mutex::new(TelemetryBuffer::new()));
    let (flush_tx, flush_rx) = tokio::sync::mpsc::unbounded_channel();
    let (metrics_reingest_tx, metrics_reingest_rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = DaemonTelemetryWorkerHandle {
        checkpoint_tx: Some(checkpoint_turns::spawn(stores.metrics)),
        buffer: buffer.clone(),
        flush_tx,
        metrics_reingest_tx,
        stores: Some(stores),
        admission: Some(admission::Admission::start(stores.metrics)),
    };
    let daemon_id = daemon_run_id().to_string();

    spawn_metrics_metadata_backfill(stores);

    tokio::spawn(async move {
        telemetry_flush_loop(buffer, daemon_id, flush_rx, metrics_reingest_rx, stores).await;
    });

    handle
}

async fn telemetry_flush_loop(
    buffer: Arc<Mutex<TelemetryBuffer>>,
    daemon_id: String,
    mut flush_rx: tokio::sync::mpsc::UnboundedReceiver<FlushRequest>,
    mut metrics_reingest_rx: tokio::sync::mpsc::UnboundedReceiver<MetricsReingestRequest>,
    stores: TelemetryStores,
) {
    let started_at = std::time::Instant::now();
    let mut next_heartbeat_at = started_at + DAEMON_LOG_HEARTBEAT_INTERVAL;
    let mut next_flush = next_telemetry_flush_at(Instant::now());
    let mut metrics_reingest_requests: Vec<MetricsReingestRequest> = Vec::new();

    loop {
        let completion = tokio::select! {
            _ = sleep_until(next_flush) => None,
            Some(request) = flush_rx.recv() => match request {
                FlushRequest::Await(sender) => Some(sender),
                FlushRequest::Notes => {
                    if let Err(error) = tokio::task::spawn_blocking(move || flush_notes_with(Some(stores))).await {
                        tracing::error!(%error, "notes flush task panicked");
                    }
                    // Notes alone must not postpone the next periodic flush.
                    continue;
                }
            },
            Some(request) = metrics_reingest_rx.recv() => {
                metrics_reingest_requests.push(request);
                None
            }
        };

        for request in metrics_reingest_requests.drain(..) {
            let result = tokio::task::spawn_blocking(move || {
                reingest_metrics_in_db(stores, request.from_ts, request.to_ts)
            })
            .await
            .map_err(|error| format!("metrics reingestion task panicked: {error}"))
            .and_then(|result| result);
            let _ = request.completion.send(result);
        }

        let now = std::time::Instant::now();
        let heartbeat = if now >= next_heartbeat_at && daemon_log_upload_enabled() {
            while next_heartbeat_at <= now {
                next_heartbeat_at += DAEMON_LOG_HEARTBEAT_INTERVAL;
            }
            Some(daemon_heartbeat_event(started_at.elapsed()))
        } else {
            None
        };

        let flush_mode = if completion.is_none() {
            FlushMode::Periodic
        } else {
            FlushMode::Await
        };
        let snapshot = {
            let mut buf = buffer.lock().await;
            if let Some(event) = heartbeat {
                buf.ingest_daemon_logs(vec![event]);
            }
            take_telemetry_flush_snapshot(&mut buf, flush_mode)
        };

        // Flush in a blocking task since the underlying HTTP clients are synchronous.
        let daemon_id_for_flush = daemon_id.clone();
        let flush_started_at = std::time::Instant::now();
        let flush_result = tokio::task::spawn_blocking(move || {
            let requeue_daemon_logs = if let Some(snapshot) = snapshot {
                flush_telemetry_batch(snapshot, &daemon_id_for_flush, stores)
            } else {
                flush_pending_metrics(stores);
                Vec::new()
            };
            let await_status = collect_await_flush_status(flush_mode, stores);
            (requeue_daemon_logs, await_status)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::error!(%e, "telemetry flush task panicked");
            (Vec::new(), None)
        });
        let flush_elapsed = flush_started_at.elapsed();
        if flush_elapsed > FLUSH_INTERVAL {
            tracing::warn!(
                elapsed_ms = flush_elapsed.as_millis(),
                interval_ms = FLUSH_INTERVAL.as_millis(),
                "telemetry flush exceeded its scheduling interval"
            );
        }

        let (requeue_daemon_logs, await_status) = flush_result;

        if let (Some(sender), Some(status)) = (completion, await_status) {
            let _ = sender.send(status);
        }

        if !requeue_daemon_logs.is_empty() {
            buffer
                .lock()
                .await
                .requeue_failed_daemon_logs(requeue_daemon_logs);
        }
        next_flush = next_telemetry_flush_at(Instant::now());
    }
}

fn reingest_metrics_in_db(
    stores: TelemetryStores,
    from_ts: Option<u32>,
    to_ts: Option<u32>,
) -> Result<usize, String> {
    use crate::model::repository::error::PersistenceError;
    use crate::model::repository::metrics_db::MetricsReingestScope;

    let scope = MetricsReingestScope::from_bounds(from_ts, to_ts).map_err(str::to_string)?;
    let mut db = stores
        .metrics
        .lock()
        .map_err(|_| PersistenceError::LockPoisoned { what: "metrics DB" }.to_string())?;
    db.reingest_metrics(scope)
        .map_err(|error| error.to_string())
}

/// A runtime environment value, else the value compiled into the binary;
/// an empty runtime value disables the setting.
fn non_empty_setting(runtime: Option<String>, compiled: Option<&str>) -> Option<String> {
    runtime
        .or_else(|| compiled.map(str::to_string))
        .filter(|s| !s.is_empty())
}

fn take_telemetry_flush_snapshot(
    buffer: &mut TelemetryBuffer,
    flush_mode: FlushMode,
) -> Option<TelemetryBuffer> {
    if flush_mode == FlushMode::Periodic && buffer.is_empty() {
        None
    } else {
        Some(buffer.take())
    }
}

fn next_telemetry_flush_at(completed_at: Instant) -> Instant {
    completed_at + FLUSH_INTERVAL
}

fn flush_telemetry_batch(
    batch: TelemetryBuffer,
    daemon_id: &str,
    stores: TelemetryStores,
) -> Vec<DaemonLogEvent> {
    let config = crate::config::Config::get();
    let distinct_id = get_or_create_distinct_id();

    let has_sentry_events =
        !batch.errors.is_empty() || !batch.performances.is_empty() || !batch.messages.is_empty();
    let sentry = has_sentry_events
        .then(|| SentrySink::from_config(config, &distinct_id))
        .flatten();
    let posthog = (!batch.messages.is_empty())
        .then(|| PostHogSink::from_config(config, &distinct_id))
        .flatten();
    // Each destination sends on its own thread, so a slow or unreachable one
    // does not delay the others. The scope joins before the flush continues.
    std::thread::scope(|scope| {
        if let Some(sentry) = &sentry {
            scope.spawn(|| sentry.send(&batch.errors, &batch.performances, &batch.messages));
        }
        if let Some(posthog) = &posthog {
            scope.spawn(|| posthog.send(&batch.messages));
        }
    });

    // Flush CAS records
    if !batch.cas_records.is_empty() {
        flush_cas(batch.cas_records, stores);
    }

    // Flush pending notes (reads directly from notes-db; no-op when kind != Http).
    flush_notes_with(Some(stores));

    flush_pending_metrics(stores);

    if batch.daemon_logs.is_empty() {
        Vec::new()
    } else {
        dispatch_daemon_log_upload(batch.daemon_logs, daemon_id, &distinct_id)
    }
}

fn collect_await_flush_status(
    flush_mode: FlushMode,
    stores: TelemetryStores,
) -> Option<FlushStatus> {
    collect_await_flush_status_with(
        flush_mode,
        || flush_notes_for_await(stores),
        || count_pending_metrics_for_await(stores),
    )
}

fn collect_await_flush_status_with<Notes, Metrics>(
    flush_mode: FlushMode,
    flush_notes: Notes,
    count_metrics: Metrics,
) -> Option<FlushStatus>
where
    Notes: FnOnce() -> usize,
    Metrics: FnOnce() -> usize,
{
    if flush_mode == FlushMode::Periodic {
        return None;
    }

    Some(FlushStatus {
        metrics_remaining: count_metrics(),
        notes_remaining: flush_notes(),
    })
}

#[cfg(test)]
mod worker_tests;
