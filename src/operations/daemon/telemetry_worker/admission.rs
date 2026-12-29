//! Reserve async capacity before touching Tokio's blocking pool. Only one
//! submitted batch can occupy a blocking thread waiting for the SQLite writer.
use super::{MetricEvent, TelemetryStores};
use crate::metrics::attrs::attr_pos;
use crate::metrics::pos_encoded::sparse_get_string;
use crate::metrics::types::MetricEventId;
use crate::model::repository::metrics_db::EvidenceWrite;
use tokio::sync::Semaphore;

static SLOTS: Semaphore = Semaphore::const_new(128);
static BYTES: Semaphore = Semaphore::const_new(32 * 1024 * 1024);
static WRITER: Semaphore = Semaphore::const_new(1);

pub(super) fn enqueue(
    stores: Option<TelemetryStores>,
    events: Vec<MetricEvent>,
) -> Result<(), String> {
    if events.is_empty() {
        return Ok(());
    }
    let writer = stores.ok_or("metrics writer unavailable")?.metrics;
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
    tokio::spawn(async move {
        let Ok(turn) = WRITER.acquire().await else {
            return;
        };
        let result = tokio::task::spawn_blocking(move || {
            let _guards = (turn, slot, bytes, priority);
            writer
                .lock()
                .map_err(|_| "metrics writer unavailable".to_owned())?
                .insert_events(&rows)
                .map_err(|e| e.to_string())
        })
        .await;
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::warn!(%error, "failed to store metrics"),
            Err(error) => tracing::error!(%error, "metrics writer task failed"),
        }
    });
    Ok(())
}
